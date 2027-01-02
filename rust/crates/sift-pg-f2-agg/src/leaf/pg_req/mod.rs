pub(crate) mod scan;
use crate::scan::batch::bridge::CF2AggPart;
use crate::scan::layout::OrderedScan;
use crate::scan::layout::ScanState;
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
    ) -> *mut sift_pg_sys::pg::Const;
    pub(crate) fn sift_f2as_set_param(pli: *mut sift_pg_sys::pg::ParamListInfoData, value: u64);
}
#[cfg(feature = "testing")]
fn f2as_visit_ids() -> &'static [usize; 14] {
    static IDS: std::sync::OnceLock<[usize; 14]> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        const SPECS: [(&[u8], &[u8]); 14] = [
            (b"col.scan.schedule", b"agg_scan_plan_stream.visits"),
            (b"col.scan.schedule", b"agg_scan_morsel_stream.visits"),
            (b"table.delta.coverage", b"agg_morsel_set_cdview.visits"),
            (b"col.scan.schedule", b"agg_scan_plan.visits"),
            (b"col.scan.schedule", b"agg_scan_morsel_begin.visits"),
            (b"col.journal.lookup.mvcc", b"mvcc_check_cached.visits"),
            (b"col.scan.ordered", b"ord_cur_sort.visits"),
            (b"col.scan.ordered", b"order_inputs.visits"),
            (b"col.scan.ordered", b"sort_begin.visits"),
            (b"col.scan.ordered", b"sort_row.visits"),
            (b"agg.projection.merge", b"open_stream.visits"),
            (b"agg.projection.merge", b"open_streams.visits"),
            (b"col.scan.schedule", b"add_part_units.visits"),
            (b"col.scan.schedule", b"f2_store_par_plan.visits"),
        ];
        let (phases, resources) = (sift_pg_base::pg::bounds::phases(), sift_pg_base::pg::bounds::resources());
        let mut out = [usize::MAX; 14];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(core::ffi::CStr::to_bytes) else { continue };
            let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(core::ffi::CStr::to_bytes) else {
                continue;
            };
            for (k, &(wp, wr)) in SPECS.iter().enumerate() {
                if p == wp && rid == wr {
                    out[k] = i;
                }
            }
        }
        out
    })
}
pub(crate) fn sift_f2as_pg_phase(which: c_int) {
    #[cfg(feature = "testing")]
    if let Ok(idx) = usize::try_from(which)
        && let Some(&id) = f2as_visit_ids().get(idx)
        && id < 4096
    {
        unsafe {
            sift_pg_base::pg::bounds::sift_backend_visits[id] =
                sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_f2as_slot_create(r: *mut expr::F2AsSlotCreate);
    pub(crate) fn sift_f2as_slot_drop(r: *mut expr::F2AsSlotDrop);
    pub(crate) fn sift_f2as_slot_attr(r: *mut expr::F2AsSlotAttr);
    pub(crate) fn sift_f2as_tuple_form(r: *mut expr::F2AsTupleForm);
    pub(crate) fn sift_f2as_attr_info(r: *mut expr::F2AsAttrInfo);
    pub(crate) fn sift_f2as_sort_begin(r: *mut expr::F2AsSortBegin);
    pub(crate) fn sift_f2as_sort_put(r: *mut expr::F2AsSortPut);
    pub(crate) fn sift_f2as_sort_get(r: *mut expr::F2AsSortGet);
    pub(crate) fn sift_f2as_sort_action(r: *mut expr::F2AsSortAction);
    pub(crate) fn sift_f2as_index_scan(r: *mut expr::F2AsIndexScan);
    pub(crate) fn sift_f2as_ioss_take(r: *mut expr::F2AsIossTake);
    pub(crate) fn sift_f2as_snapshot(r: *mut expr::F2AsSnapshot);
    pub(crate) fn sift_f2as_interrupts();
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
    pub(crate) fn sift_f2as_make_var(r: *mut expr::F2AsMakeVar);
    pub(crate) fn sift_f2as_null_test(r: *mut expr::F2AsNullTest);
    pub(crate) fn sift_f2as_relabel(r: *mut expr::F2AsRelabel);
    pub(crate) fn sift_f2as_op_clause(r: *mut expr::F2AsOpClause);
    pub(crate) fn sift_f2as_bool_not(r: *mut expr::F2AsBoolNot);
    pub(crate) fn sift_f2as_scalar_array(r: *mut expr::F2AsScalarArray);
    pub(crate) fn sift_f2as_implied(r: *mut expr::F2AsImplied);
    pub(crate) fn sift_f2as_immutable(r: *mut expr::F2AsImmutable);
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
    pub(crate) fn sift_f2as_consume(r: *mut expr::F2AsConsume);
    pub(crate) fn sift_f2as_sink(r: *mut expr::F2AsSink);
    pub(crate) fn sift_f2as_compare(r: *mut expr::F2AsCompare);
    pub(crate) fn sift_f2as_lookup(r: *mut expr::F2AsLookup);
    pub(crate) fn sift_f2as_row(r: *mut expr::F2AsRow);
}
unsafe extern "C" fn f2as_ord_sink_cb(a: *mut u8, b: *const crate::leaf::pg::CF2Batch) {
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| crate::scan::ord_cursor::sift_r3_rs_ord_sink(a.cast(), b, eb))
    };
}
pub(crate) unsafe extern "C" fn f2as_arms_consume_cb(c: *mut u8, arm: c_int, m: *const u64, na: u16) {
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::source::scan_arms::sift_r3_rs_arms_consume(c.cast(), arm, m, na, eb)
        })
    };
}
unsafe extern "C" fn f2as_arms_sink_cb(a: *mut u8, b: Option<&crate::leaf::pg::CF2Batch>) {
    let Some(b) = b else { return };
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| crate::source::scan_arms::sift_r3_rs_arms_sink(a.cast(), b, eb))
    };
}
pub(crate) unsafe extern "C" fn f2as_arms_mask_cb(c: *mut u8, arm: c_int, l: *const u64, o: *mut u64) -> u16 {
    let mut r = 0u16;
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::source::scan_arms::sift_r3_rs_arms_mask(c.cast(), arm, l, o, &mut r, eb)
        })
    };
    r
}
unsafe extern "C" fn f2as_hybrid_sink_cb(a: *mut u8, b: *const u8) {
    unsafe { sift_r3_rs_cb_dispatch(1, a.cast(), b.cast_mut().cast(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_store_unit_cb(a: *mut u8, st: *mut u8, e: *const u8, tv: *const u8, _v: u64, d: *const u8) {
    unsafe { sift_r3_rs_cb_dispatch(2, a.cast(), st.cast(), e.cast_mut().cast(), tv.cast_mut().cast(), d as u64) };
}
unsafe extern "C" fn f2as_ord_release_cb(a: *mut u8) {
    unsafe { sift_r3_rs_cb_dispatch(3, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_pin_slot_cb(a: *mut u8) {
    unsafe { sift_r3_rs_cb_dispatch(4, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_sort_put_key_cb(s: *mut u8, k: u64) {
    unsafe { sift_r3_rs_cb_dispatch(6, s.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), k) };
}
unsafe extern "C" fn f2as_key_leaf_cb(
    idx: Option<&sift_abi::HostRel>,
    att: c_int,
    k: *const core::ffi::c_char,
    len: c_int,
) -> c_int {
    let Some(idx) = idx else { return -1 };
    unsafe {
        let rel = sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(idx.as_ptr());
        sift_pg_f2_storage::storage::root::rel::rel::sift_f2_key_leaf(rel, att, k, len)
    }
}
unsafe extern "C" fn f2as_ord_row_qcmp(a: *const u8, b: *const u8, arg: *mut u8) -> c_int {
    unsafe { crate::scan::ord_cursor::ord_row_cmp(arg.cast(), a.cast(), b.cast()) }
}
extern "C" fn f2as_vm_trusted_cb(arg: Option<&mut crate::scan::batch::bridge::CF2AggCtx>) -> bool {
    let Some(c) = arg else { return false };
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    let untrusted = unsafe {
        let mvcc = !c.snap.is_null()
            && (*c.snap.cast::<sift_pg_sys::pg::SnapshotData>()).snapshot_type
                == sift_pg_sys::pg::SnapshotType::SNAPSHOT_MVCC;
        !mvcc
            || sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_manifest_now(&*c.index) != (*c.plan).manifest_version
    };
    c.vm_untrusted |= untrusted;
    !c.vm_untrusted
}
#[inline]
pub(crate) fn cbs_main() -> [*mut c_void; 10] {
    [
        f2as_ord_sink_cb as *const () as *mut c_void,
        f2as_arms_sink_cb as *const () as *mut c_void,
        crate::leaf::trampolines::sift_f2_agg_sink as *const () as *mut c_void,
        crate::preagg::core::granule::sift_agg_preagg_try_granule as *const () as *mut c_void,
        f2as_hybrid_sink_cb as *const () as *mut c_void,
        f2as_store_unit_cb as *const () as *mut c_void,
        f2as_ord_release_cb as *const () as *mut c_void,
        f2as_pin_slot_cb as *const () as *mut c_void,
        f2as_key_leaf_cb as *const () as *mut c_void,
        f2as_sort_put_key_cb as *const () as *mut c_void,
    ]
}
pub(crate) fn cbs_main2() -> [*mut c_void; 2] {
    [f2as_vm_trusted_cb as *const () as *mut c_void, f2as_ord_row_qcmp as *const () as *mut c_void]
}
pub(crate) fn cbs_ext() -> expr::F2AsCosts {
    let mut r = expr::F2AsCosts { ..Default::default() };
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_f2as_costs(&mut r, &mut eb) };
    r
}
#[inline]
pub(crate) unsafe fn try_pg_err<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, f: F) -> (SiftStatus, Option<T>) {
    let mut out = None;
    let status = unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            out = Some(f());
        })
    };
    (status, out)
}
#[inline]
pub(crate) unsafe fn try_pg_or<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, default: T, f: F) -> T {
    unsafe { sift_pg_base::pg::pg_try_eb_or(err, default, f).1 }
}
#[inline]
pub(crate) unsafe fn try_pg_in_mcxt<T, F: FnOnce() -> T>(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, Option<T>) {
    unsafe {
        let _mcxt = (!cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx));
        try_pg_err(err, f)
    }
}
#[inline]
fn target_mcxt(cx: Option<&HostMemCtx>) -> *mut HostMemCtx {
    cx.map_or_else(|| sift_pg_base::pg::mcxt_current(), HostMemCtx::as_ptr)
}
pub(crate) unsafe fn f2_palloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void {
    let sz = bytes.max(1);
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            let t = target_mcxt(cx.as_ref());
            if zero {
                sift_pg_base::pg::server::MemoryContextAllocZero(t, sz)
            } else {
                sift_pg_base::pg::server::MemoryContextAlloc(t, sz)
            }
            .cast()
        })
    }
}
pub(crate) unsafe fn f2_palloc_aligned(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    flags: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            sift_pg_base::pg::server::MemoryContextAllocAligned(
                target_mcxt(cx.as_ref()),
                bytes.max(1),
                align,
                flags as c_int,
            )
            .cast()
        })
    }
}
pub(crate) fn f2_cur_mcxt() -> *mut HostMemCtx {
    // SAFETY: Called on a PostgreSQL backend thread.
    sift_pg_base::pg::mcxt_current()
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
                name.as_ptr().cast_mut(),
                &mut context,
                err,
            ),
            1 => crate::leaf::pg_req::scan::sift_pg_f2scan_mem_allocset_exact_create(
                parent.cast(),
                name.as_ptr().cast_mut(),
                &mut context,
                err,
            ),
            _ => match sift_pg_base::pg::mcxt::mcxt_create_small(parent, name) {
                Ok(cx) => {
                    context = cx.cast();
                    SiftStatus::Ok
                }
                Err(e) => sift_pg_base::guard::write_error(err, &e),
            },
        }
    };
    context.cast()
}
#[inline]
pub(crate) unsafe fn f2_rel_open(kind: i32, oid: u32, lock: i32, err: *mut SiftErrBuf) -> *mut HostRel {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || match kind {
            0 => sift_pg_base::pg::server::relation_open(oid, lock as c_int),
            1 => sift_pg_base::pg::server::index_open(oid, lock as c_int),
            _ => sift_pg_base::pg::server::table_open(oid, lock as c_int),
        })
    }
}
#[inline]
pub(crate) unsafe fn f2_rel_close(kind: i32, rel: *mut HostRel, lock: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || match kind {
            0 => sift_pg_base::pg::externs::relation_close(rel, lock as c_int),
            1 => sift_pg_base::pg::externs::index_close(rel, lock as c_int),
            _ => sift_pg_base::pg::externs::table_close(rel, lock as c_int),
        })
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
    let mut r = expr::F2AsAttrInfo { ..Default::default() };
    r.index = idx;
    r.descriptor = td.cast();
    let st = unsafe { sift_f2as_attr_info(&mut r, err) };
    (st, r)
}
#[inline]
pub(crate) unsafe fn f2_type_oid(sub: i32, u0: u32, p0: *mut c_void, err: *mut SiftErrBuf) -> u32 {
    let mut r = expr::F2AsTypeOid { ..Default::default() };
    r.kind = sub;
    r.oid = u0;
    r.node = p0.cast();
    let _ = unsafe { sift_f2as_type_oid(&mut r, err) };
    r.result
}
#[inline]
pub(crate) unsafe fn f2_op_strat(opno: u32, opf: u32, err: *mut SiftErrBuf) -> c_int {
    let mut r = expr::F2AsStrategy { ..Default::default() };
    r.operator = opno;
    r.family = opf;
    let _ = unsafe { sift_f2as_strategy(&mut r, err) };
    r.strategy
}
#[inline]
pub(crate) unsafe fn f2_cat_name(sub: i32, u0: u32, i2: c_int, p0: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut r = expr::F2AsCatalogName { ..Default::default() };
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
    open: unsafe fn(*mut sift_abi::HostRel, *mut *mut T, *mut SiftErrBuf) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void)> {
    unsafe {
        let rel = f2_rel_open(0, oid, 1, err);
        if rel.is_null() {
            return None;
        }
        let mut result = ptr::null_mut();
        let st = open(rel.cast(), &mut result, err);
        if st != SiftStatus::Ok {
            return None;
        }
        Some((rel.cast(), result.cast()))
    }
}
#[inline]
pub(crate) unsafe fn f2_err_msg(code: i32, msg: &std::ffi::CStr, err: *mut SiftErrBuf) -> SiftStatus {
    let mut er =
        expr::F2AsRaiseError { code: code, message: crate::common::host_arg(msg.as_ptr()), ..Default::default() };
    unsafe { sift_f2as_raise_error(&mut er, err) }
}
pub(crate) unsafe fn f2_pstrdup(cx: *mut sift_abi::HostMemCtx, s: *const c_void, err: *mut SiftErrBuf) -> *mut c_void {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            sift_pg_base::pg::externs::MemoryContextStrdup(target_mcxt(cx.as_ref()), s.cast()).cast()
        })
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
            1 => crate::preagg::ord::f2as_hybrid_sink_rs(&mut *a.cast(), &*b.cast()),
            2 => crate::proj::host::f2as_excl_store_unit_rs(a, b, c, d, core::ptr::with_exposed_provenance(u as usize)),
            3 => crate::preagg::ord::f2as_ord_release_rs(&mut *a.cast::<OrderedScan>()),
            4 => crate::preagg::ord::f2as_pin_slot_release_rs(&mut *a.cast::<CF2AggPart>()),
            6 => crate::preagg::ord::f2as_sort_put_key_rs(ScanState::of(&*a.cast()), u),
            7 => crate::proj::qual_store::f2as_proj_pick_cb_rs(a.cast()),
            8 => crate::proj::qual_store::f2as_proj_src_cb_rs(a.cast()),
            _ => {}
        }
    }
}
pub(crate) fn staged_deletions(
    rel: &sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
    err: &mut SiftErrBuf,
) -> Option<(i32, *mut c_void)> {
    let mut rows = ptr::null_mut();
    let mut count = 0;
    let status = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_stage_dead(
            rel.as_ptr(),
            &mut rows,
            snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            &mut count,
            err,
        )
    };
    (status == SiftStatus::Ok).then_some((count, rows.cast()))
}
