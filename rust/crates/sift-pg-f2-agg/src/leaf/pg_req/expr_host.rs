use super::expr;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::pg_leaves::p_u64;
use sift_pg_base::guard::ErrorText;
use sift_pg_base::pg::{borrow::PgRef, externs, mcxt, pg_try_eb};
use sift_pg_sys as sys;
use sift_pg_sys::pg;
use sift_pg_table::col_am::preds_core::{SIFT_COL_ROUND_DOWN, SIFT_COL_ROUND_UP};

const PARAM_FLAG_CONST: u16 = 0x0001;
const SIFT_AGG_BQ_RELID: u32 = 1;
const SIFT_STAT_ROWS_DIRTY: c_int = 16;
const AGG_REFUSE_PREDICATE: u32 = 2;

unsafe extern "C" {
    fn sift_f2as_cb_ioss(
        rel: *mut HostRel,
        vis: *mut bool,
        cov: *mut bool,
        want: *mut *mut pg::Bitmapset,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_f2as_cb_eval_const(
        spec: *const u8,
        r: *const pg::Node,
        out: *mut u64,
        isnull: *mut bool,
        valid: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_f2as_cb_bare_datum(
        typid: u32,
        bytes: *const c_char,
        len: u32,
        cx: *mut HostMemCtx,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_f2as_cb_drain(scan: *mut u8, emit: *mut u8, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_f2as_cb_qguard(rel: *mut HostRel, cb: *mut u8, st: *mut u8, msg: *const c_char) -> bool;
    fn sift_f2as_cb_corrupt(rel: *mut HostRel, seg: u64, msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_f2as_cb_filter(cb: *mut u8, cx: *mut u8, f: *const u8) -> bool;
    fn sift_f2as_cb_invoke(cb: *mut u8, cx: *mut u8);
    fn sift_f2as_cb_consume(cb: *mut u8, cx: *mut u8, row: *const u8);
    fn sift_f2as_cb_sink(cb: *mut u8, cx: *mut u8, part: *mut u8, last: bool, res: *mut u8) -> bool;
    fn sift_f2as_cb_cmp(cb: *mut u8, cx: *mut u8, l: *const u8, r: *const u8) -> bool;
    fn sift_f2as_cb_lookup(cb: *mut u8, cx: *mut u8, k: u64, i: u32) -> *const u64;
    fn sift_f2as_cb_row(cb: *mut u8, cx: *mut u8, tid: u64, row: *const u8);
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_f2_scan_stats: [i64; 15];
    static sift_test_col_open_gate: c_int;
}

#[repr(C)]
struct F2AsDpredCtx {
    attno: i16,
    vartype: u32,
    collid: u32,
    typmod: i32,
}

unsafe extern "C" fn f2as_rest_sink_cb(a: *mut u8, b: *const u8) {
    // SAFETY: delegates to Rust callback dispatcher.
    unsafe { super::sift_r3_rs_cb_dispatch(0, a.cast(), b.cast_mut().cast(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_proj_pick_cb(a: *mut u8) {
    // SAFETY: delegates to Rust callback dispatcher.
    unsafe { super::sift_r3_rs_cb_dispatch(7, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_proj_src_cb(a: *mut u8) {
    // SAFETY: delegates to Rust callback dispatcher.
    unsafe { super::sift_r3_rs_cb_dispatch(8, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}

unsafe extern "C-unwind" fn f2as_dpred_mut(n: *mut pg::Node, c: *mut core::ffi::c_void) -> *mut pg::Node {
    if n.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `n` is a live PG `Node` and `c` points to `F2AsDpredCtx`.
    unsafe {
        let ctx = &*c.cast::<F2AsDpredCtx>();
        if (*n).type_ == pg::NodeTag::T_Var {
            let v = &*n.cast::<pg::Var>();
            if v.varattno == ctx.attno && v.varlevelsup == 0 {
                let p = pg::palloc0(core::mem::size_of::<pg::Param>()).cast::<pg::Param>();
                (*p).xpr.type_ = pg::NodeTag::T_Param;
                (*p).paramkind = pg::ParamKind::PARAM_EXTERN;
                (*p).paramid = 1;
                (*p).paramtype = ctx.vartype;
                (*p).paramtypmod = ctx.typmod;
                (*p).paramcollid = ctx.collid;
                (*p).location = v.location;
                return p.cast();
            }
        }
        pg::expression_tree_mutator_impl(n, Some(f2as_dpred_mut), c)
    }
}

macro_rules! f2as_read {
    ($($name:ident($r:ident: *mut expr::$req:ident) => $body:expr;)*) => {$(
        #[inline]
        pub(crate) unsafe fn $name(r_raw: *mut expr::$req, _err: *mut SiftErrBuf) -> SiftStatus {
            // SAFETY: caller passes a live request struct matching the F2As contract.
            unsafe {
                let $r = &mut *r_raw;
                $body;
            }
            SiftStatus::Ok
        }
    )*};
}

macro_rules! f2as_call {
    ($($name:ident($r:ident: *mut expr::$req:ident) => $body:expr;)*) => {$(
        #[inline]
        pub(crate) unsafe fn $name(r_raw: *mut expr::$req, err: *mut SiftErrBuf) -> SiftStatus {
            // SAFETY: caller passes a live request struct and error buffer for PG_TRY.
            unsafe {
                pg_try_eb(err, || {
                    let $r = &mut *r_raw;
                    $body;
                })
            }
        }
    )*};
}

pub(crate) unsafe fn sift_f2as_make_const(
    typ: u32,
    coll: u32,
    len: c_int,
    value: u64,
    byval: bool,
    err: *mut SiftErrBuf,
) -> *mut pg::Const {
    let mut out = ptr::null_mut();
    // SAFETY: allocates a PG Const inside `pg_try_eb`.
    let st = unsafe { pg_try_eb(err, || out = pg::makeConst(typ, -1, coll, len, value as usize, false, byval)) };
    if st.is_ok() { out } else { ptr::null_mut() }
}

pub(crate) unsafe fn sift_f2as_set_param(pli: *mut pg::ParamListInfoData, value: u64) {
    // SAFETY: `pli` has at least 1 parameter slot from `makeParamList(1)`.
    unsafe {
        let p = (*pli).params.as_mut_ptr();
        (*p).isnull = false;
        (*p).value = value as usize;
    }
}

pub(crate) unsafe fn sift_f2as_interrupts(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: checks PostgreSQL interrupt pending flag inside `pg_try_eb`.
    unsafe {
        pg_try_eb(err, || {
            if (&raw const pg::InterruptPending).read_volatile() != 0 {
                pg::ProcessInterrupts();
            }
        })
    }
}

pub(crate) unsafe fn sift_f2as_scan_gate(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    // SAFETY: test phase wait inside `pg_try_eb`.
    return unsafe { pg_try_eb(err, || externs::sift_test_phase_wait(29)) };
    #[cfg(not(feature = "testing"))]
    {
        let _ = err;
        SiftStatus::Ok
    }
}

f2as_call! {
    sift_f2as_slot_create(r: *mut expr::F2AsSlotCreate) => {
        let ops = if r.minimal { &raw const pg::TTSOpsMinimalTuple } else { &raw const pg::TTSOpsVirtual };
        r.slot = pg::MakeSingleTupleTableSlot(r.descriptor.cast(), ops).cast();
    };
    sift_f2as_slot_drop(r: *mut expr::F2AsSlotDrop) => pg::ExecDropSingleTupleTableSlot(r.slot.cast());
    sift_f2as_slot_attr(r: *mut expr::F2AsSlotAttr) => {
        r.datum = pg::slot_getattr(r.slot.cast(), r.attribute, &mut r.is_null) as u64;
    };
    sift_f2as_tuple_form(r: *mut expr::F2AsTupleForm) => {
        r.tuple = if r.is_index {
            pg::index_form_tuple(r.descriptor.cast(), r.values.cast(), r.nulls).cast()
        } else {
            pg::heap_form_tuple(r.descriptor.cast(), r.values.cast(), r.nulls).cast()
        };
    };
    sift_f2as_sort_begin(r: *mut expr::F2AsSortBegin) => {
        r.sort = pg::tuplesort_begin_heap(
            r.descriptor.cast(), r.keys, r.attributes.cast(), r.operators.cast(),
            r.collations.cast(), r.nulls_first.cast(), r.work_mem, ptr::null_mut(),
            pg::TUPLESORT_RANDOMACCESS,
        ).cast();
    };
    sift_f2as_sort_put(r: *mut expr::F2AsSortPut) => pg::tuplesort_puttupleslot(r.sort.cast(), r.slot.cast());
    sift_f2as_sort_get(r: *mut expr::F2AsSortGet) => {
        r.found = pg::tuplesort_gettupleslot(r.sort.cast(), r.forward, false, r.slot.cast(), ptr::null_mut());
        if r.found {
            let sl = r.slot.cast::<pg::TupleTableSlot>();
            let natts = (*(*sl).tts_tupleDescriptor).natts;
            if i32::from((*sl).tts_nvalid) < natts {
                pg::slot_getsomeattrs_int(sl, natts);
            }
        }
    };
    sift_f2as_sort_action(r: *mut expr::F2AsSortAction) => match r.action {
        0 => pg::tuplesort_performsort(r.sort.cast()),
        1 => pg::tuplesort_rescan(r.sort.cast()),
        2 => pg::tuplesort_markpos(r.sort.cast()),
        3 => pg::tuplesort_restorepos(r.sort.cast()),
        _ => pg::tuplesort_end(r.sort.cast()),
    };
    sift_f2as_index_scan(r: *mut expr::F2AsIndexScan) => {
        let sc = pg::RelationGetIndexScan(r.index.cast(), r.keys, r.order_by);
        let flags = sift_pg_runtime::crt::host::io_meta::sift_meta_peek_format(r.index).flags;
        sift_pg_agg_plan_cold::plan::quarantine::pg::sift_quarantine_net(r.index, flags);
        #[cfg(feature = "testing")]
        if sift_test_col_open_gate != 0 {
            let mut hold_eb = SiftErrBuf::zero();
            let st = externs::sift_test_hold_try(i64::from(sift_test_col_open_gate), &mut hold_eb);
            if !st.is_ok() {
                externs::sift_pg_raise_status(ptr::null_mut(), st, &hold_eb);
            }
        }
        r.scan = sc.cast();
    };
    sift_f2as_ioss_take(r: *mut expr::F2AsIossTake) => {
        let mut cb_eb = SiftErrBuf::zero();
        let st = sift_f2as_cb_ioss(r.scan.cast(), &mut r.visible, &mut r.covered, r.data.cast(), &mut r.taken, &mut cb_eb);
        if !st.is_ok() {
            externs::sift_pg_raise_status(ptr::null_mut(), st, &cb_eb);
        }
    };
    sift_f2as_snapshot(r: *mut expr::F2AsSnapshot) => {
        let sn = r.snapshot.cast::<pg::SnapshotData>();
        r.mvcc = !sn.is_null() && (*sn).snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC;
        r.snapshot_cid = if sn.is_null() { 0 } else { (*sn).curcid };
        r.current_cid = pg::GetCurrentCommandId(false);
        r.serializable = pg::XactIsoLevel == pg::XACT_SERIALIZABLE as c_int;
        r.has_active = pg::ActiveSnapshotSet();
        r.active = (if r.has_active { pg::GetActiveSnapshot() } else { pg::GetTransactionSnapshot() }).cast();
        r.conflict = !r.active.is_null() && !r.relation.is_null() && r.serializable
            && pg::CheckForSerializableConflictOutNeeded(r.relation.cast(), sn);
    };
    sift_f2as_scan_count(r: *mut expr::F2AsScanCount) => sift_pg_f2_storage::storage::build::scan::sift_f2_scan_count(r.scan.cast());
    sift_f2as_scan_collect(r: *mut expr::F2AsScanCollect) => sift_pg_f2_storage::storage::build::scan::exec_walk::sift_f2_scan_collect(r.scan.cast(), r.batch.cast());
    sift_f2as_emit_tid(r: *mut expr::F2AsEmitTid) => {
        let scan = r.scan.cast::<pg::IndexScanDescData>();
        let addr = r.tid >> 1;
        let blk = (addr >> 16) as u32;
        (*scan).xs_heaptid.ip_blkid.bi_hi = (blk >> 16) as u16;
        (*scan).xs_heaptid.ip_blkid.bi_lo = blk as u16;
        (*scan).xs_heaptid.ip_posid = (addr & 0xFFFF) as u16;
        (*scan).xs_recheck = (r.tid & 1) != 0;
        if (*scan).xs_want_itup {
            (*scan).xs_hitup = crate::proj::ordered_tuples::sift_f2_returned_tuple(&*r.scan.cast(), &*r.batch.cast());
        }
    };
    sift_f2as_scan_append(r: *mut expr::F2AsScanAppend) => {
        r.result = crate::scan::bridge::sift_f2_scan_append_ext(r.scan.cast::<sift_abi::HostF2Scan>().as_mut(), r.count);
    };
    sift_f2as_scan_plan(r: *mut expr::F2AsScanPlan) => {
        r.plan = sift_pg_f2_storage::storage::build::scan::sift_f2_scan_plan_get(r.scan.cast(), r.key.cast()).cast_mut().cast();
    };
    sift_f2as_part_wanted(r: *mut expr::F2AsPartWanted) => {
        r.wanted = sift_pg_f2_storage::storage::build::scan::sift_f2_part_wanted(r.part.cast(), r.keys.cast(), r.window.cast());
    };
    sift_f2as_slab_wanted(r: *mut expr::F2AsSlabWanted) => {
        r.wanted = sift_pg_f2_storage::storage::build::scan::sparse_run::sift_f2_slab_wanted(r.slab.cast(), r.keys.cast(), r.window.cast(), r.spec.cast());
    };
    sift_f2as_key_set(r: *mut expr::F2AsKeySet) => {
        r.valid = sift_pg_f2_storage::storage::part::prune::sift_f2_key_set(r.relation, r.spec.cast(), r.predicates.cast(), r.count, r.keys.cast());
    };
    sift_f2as_key_union(r: *mut expr::F2AsKeyUnion) => {
        sift_pg_f2_storage::storage::part::prune::sift_f2_key_set_union(r.dest.cast(), r.left.cast(), r.right.cast(), r.spec.cast());
    };
    sift_f2as_time_window(r: *mut expr::F2AsTimeWindow) => {
        r.valid = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_time_window(r.spec.cast(), r.predicates.cast(), r.count, r.window.cast());
    };
    sift_f2as_key_plan(r: *mut expr::F2AsKeyPlan) => {
        sift_pg_f2_storage::storage::part::marks::sift_f2_key_plan(r.relation.cast(), r.spec.cast(), r.predicates.cast(), r.count, r.keys.cast(), r.plan.cast());
    };
    sift_f2as_rel_key_spec(r: *mut expr::F2AsRelKeySpec) => {
        r.valid = sift_pg_f2_storage::storage::part::marks::sift_f2_rel_key_spec(r.relation.cast(), r.spec.cast());
    };
    sift_f2as_row_bound(r: *mut expr::F2AsRowBound) => {
        sift_pg_f2_storage::storage::meta::key_plan_probe::sift_key_plan_row_bound(r.key.cast(), r.plan.cast(), r.operator as i32, r.value.cast(), r.count);
    };
    sift_f2as_build_keys(r: *mut expr::F2AsBuildKeys) => {
        sift_pg_f2_storage::storage::meta::key_plan::sift_key_plan_build(r.plan.cast(), r.predicates.cast(), r.count, r.keys.cast());
    };
    sift_f2as_order_matches(r: *mut expr::F2AsOrderMatches) => {
        r.matches = sift_pg_f2_storage::storage::root::plan::cost::sift_f2_native_order_matches(&*r.scan.cast());
    };
    sift_f2as_drain(r: *mut expr::F2AsDrain) => {
        let mut cb_eb = SiftErrBuf::zero();
        let st = sift_f2as_cb_drain(r.scan.cast(), r.emit.cast(), &mut cb_eb);
        if !st.is_ok() {
            externs::sift_pg_raise_status(ptr::null_mut(), st, &cb_eb);
        }
    };
    sift_f2as_compile_preds(r: *mut expr::F2AsCompilePreds) => sift_pg_f2_storage::storage::build::scan::compile_preds(r.scan.cast(), r.predicates.cast());
    sift_f2as_scan_slab(r: *mut expr::F2AsScanSlab) => {
        sift_pg_f2_storage::storage::build::scan::exec_walk::scan_slab(r.relation, r.scan.cast(), r.store.cast(), r.schema.cast(), r.entry.cast(), r.head, r.pending.cast(), r.snapshot);
    };
    sift_f2as_scan_span(r: *mut expr::F2AsScanSpan) => {
        sift_pg_f2_storage::storage::build::scan::exec_gran::scan_span(r.relation, r.scan.cast(), r.schema.cast(), r.pin.cast(), r.predicates.cast(), r.start, r.end, r.pending.cast(), r.snapshot);
    };
    sift_f2as_open_slot(r: *mut expr::F2AsOpenSlot) => {
        r.opened = sift_pg_f2_storage::storage::build::scan::exec_gran::part_open_slot(
            r.relation, r.scan.cast(), r.slot.cast(), r.schema.cast(), r.entry.cast(),
            r.tail.cast(), r.manifest_version, r.pin.cast(), r.snapshot, u32::MAX, r.context.cast(),
        );
    };
    sift_f2as_note_parts(r: *mut expr::F2AsNoteParts) => {
        sift_pg_f2_storage::storage::compact::runner::vac::maint_api::sift_f2_maint_note_parts(r.relation, r.parts.cast(), r.count, r.force);
    };
    sift_f2as_invalidate(r: *mut expr::F2AsInvalidate) => {
        #[cfg(feature = "testing")]
        sift_pg_col::pg_prim::sift_col_test_inval(&*r.relation);
        #[cfg(not(feature = "testing"))]
        let _ = r;
    };
    sift_f2as_scan_preds(r: *mut expr::F2AsScanPreds) => {
        r.matched = sift_pg_col::am::index_api::scan_preds(r.scan.cast(), r.batch.cast(), r.predicates.cast());
    };
    sift_f2as_values_datum(r: *mut expr::F2AsValuesDatum) => {
        r.datum = sift_pg_runtime::root::col::types::sift_col_values_datum(r.values.cast(), r.type_id, r.length as i16, r.by_value, r.context.cast(), r.nulls.cast()) as u64;
    };
    sift_f2as_numeric_exception(r: *mut expr::F2AsNumericException) => {
        r.datum = sift_pg_f2_storage::storage::root::view::sift_f2_view_numeric_exception(r.view.cast(), r.row) as u64;
    };
    sift_f2as_key_numeric(r: *mut expr::F2AsKeyNumeric) => {
        r.datum = sift_pg_runtime::root::col::types::sift_col_key_numeric(r.scale, r.key) as u64;
    };
    sift_f2as_numeric_leaf(r: *mut expr::F2AsNumericLeaf) => {
        r.fits = sift_pg_runtime::root::col::types::sift_col_numeric_leaf_key(r.scale, r.datum as usize, Some(&mut r.key));
    };
    sift_f2as_numeric_bounds(r: *mut expr::F2AsNumericBounds) => {
        r.fits = sift_pg_runtime::root::col::types::sift_col_numeric_key_fits(r.scale, r.datum as usize);
        if r.fits {
            r.lower = sift_pg_col::types::sift_col_numeric_key(r.scale, r.datum as usize, SIFT_COL_ROUND_DOWN);
            r.upper = sift_pg_col::types::sift_col_numeric_key(r.scale, r.datum as usize, SIFT_COL_ROUND_UP);
        }
    };
    sift_f2as_bare_datum(r: *mut expr::F2AsBareDatum) => {
        let mut cb_eb = SiftErrBuf::zero();
        let st = sift_f2as_cb_bare_datum(r.type_id, r.view.cast(), r.row, r.context, &mut r.datum, &mut cb_eb);
        if !st.is_ok() {
            externs::sift_pg_raise_status(ptr::null_mut(), st, &cb_eb);
        }
    };
    sift_f2as_jsonb_datum(r: *mut expr::F2AsJsonbDatum) => {
        let mut v = core::mem::MaybeUninit::<pg::JsonbValue>::zeroed();
        let vp = v.as_mut_ptr();
        (*vp).type_ = pg::jbvType(0); // jbvNull
        let sv;
        if r.is_string {
            sv = crate::scan::fill::sift_f2_agg_text_view(r.view.cast::<sift_pg_f2_storage::storage::abi::structs::CColView>().as_ref(), r.row, false);
            (*vp).type_ = pg::jbvType(1); // jbvString
            (*vp).val.string.len = sv.len as c_int;
            (*vp).val.string.val = sv.as_bytes().as_ptr().cast_mut().cast();
        }
        r.datum = p_u64(pg::JsonbValueToJsonb(vp));
    };
    sift_f2as_text_datum(r: *mut expr::F2AsTextDatum) => {
        r.datum = p_u64(pg::cstring_to_text_with_len(r.data.cast(), r.length));
    };
    sift_f2as_detoast(r: *mut expr::F2AsDetoast) => {
        let t = pg::pg_detoast_datum_packed(r.datum as usize as *mut pg::varlena);
        r.bytes = pg::VARDATA_ANY(t.cast()).cast_mut().cast();
        r.length = pg::VARSIZE_ANY_EXHDR(t.cast()) as u32;
        r.size = pg::VARSIZE_ANY(t.cast()) as u32;
    };
    sift_f2as_copy_datum(r: *mut expr::F2AsCopyDatum) => {
        r.copy = pg::datumCopy(r.datum as usize, r.by_value, r.length) as u64;
    };
    sift_f2as_array_info(r: *mut expr::F2AsArrayInfo) => {
        let a = pg::pg_detoast_datum(r.datum as usize as *mut pg::varlena).cast::<pg::ArrayType>();
        r.element_type = (*a).elemtype;
        let ndim = (*a).ndim;
        let dims = a.add(1).cast::<c_int>();
        r.count = pg::ArrayGetNItems(ndim, dims);
        if r.deconstruct {
            sift_pg_runtime::crt::host::store::sift_store_deconstruct_array(a, r.type_id, r.values.cast(), r.nulls.cast(), &mut r.elements);
        }
    };
    sift_f2as_array_make(r: *mut expr::F2AsArrayMake) => {
        r.array = pg::construct_array(r.values.cast(), r.count, r.element_type, r.length, r.by_value, r.alignment as c_char).cast();
    };
    sift_f2as_key_value(r: *mut expr::F2AsKeyValue) => {
        sift_pg_col::am::index_api::key_value(r.type_id, -1, r.datum as usize, r.key.cast());
    };
    sift_f2as_numeric_datum(r: *mut expr::F2AsNumericDatum) => {
        r.datum = p_u64(pg::pg_detoast_datum(r.datum as usize as *mut pg::varlena));
    };
    sift_f2as_type_oid(r: *mut expr::F2AsTypeOid) => {
        r.result = match r.kind {
            0 => pg::getBaseType(r.oid),
            1 => pg::exprType(r.node.cast()),
            2 => pg::get_commutator(r.oid),
            3 => pg::get_negator(r.oid),
            4 => pg::get_opcode(r.oid),
            5 => pg::get_opclass_family(r.oid),
            6 => pg::get_opclass_input_type(r.oid),
            7 => pg::GetDefaultOpClass(r.oid, pg::BTREE_AM_OID),
            8 => sift_pg_runtime::crt::host::misc::sift_default_btree_opclass(r.oid),
            9 => sift_pg_runtime::crt::host::misc::sift_default_btree_opfamily(r.oid),
            _ => pg::get_array_type(r.oid),
        };
    };
    sift_f2as_strategy(r: *mut expr::F2AsStrategy) => {
        r.strategy = pg::get_op_opfamily_strategy(r.operator, r.family);
    };
    sift_f2as_op_properties(r: *mut expr::F2AsOpProperties) => {
        pg::get_op_opfamily_properties(r.operator, r.family, false, &mut r.strategy, &mut r.left_type, &mut r.right_type);
    };
    sift_f2as_family_member(r: *mut expr::F2AsFamilyMember) => {
        r.operator = pg::get_opfamily_member(r.family, r.left_type, r.right_type, r.strategy as i16);
    };
    sift_f2as_type_cache(r: *mut expr::F2AsTypeCache) => {
        let t = pg::lookup_type_cache(r.type_id, (pg::TYPECACHE_BTREE_OPFAMILY | pg::TYPECACHE_EQ_OPR) as c_int);
        r.family = (*t).btree_opf;
        r.input_type = (*t).btree_opintype;
        r.equality = (*t).eq_opr;
    };
    sift_f2as_type_layout(r: *mut expr::F2AsTypeLayout) => {
        let (mut el, mut ea) = (0i16, 0 as c_char);
        pg::get_typlenbyvalalign(r.type_id, &mut el, &mut r.by_value, &mut ea);
        r.length = i32::from(el);
        r.alignment = i32::from(ea);
    };
    sift_f2as_private_strategy(r: *mut expr::F2AsPrivateStrategy) => {
        r.strategy = sift_pg_agg_plan::plan::qual::exports::sift_agg_qual_private_strategy(r.operator, r.type_id);
    };
    sift_f2as_comparable(r: *mut expr::F2AsComparable) => {
        r.valid = if r.text {
            sift_pg_agg_exec::vexpr::host::sift_text_bytes_equal(r.left)
        } else {
            matches!(r.left, 20 | 21 | 23) && matches!(r.right, 20 | 21 | 23)
        };
    };
    sift_f2as_attr_type(r: *mut expr::F2AsAttrType) => {
        pg::get_atttypetypmodcoll(r.relation, r.number as i16, &mut r.type_id, &mut r.typmod, &mut r.collation);
    };
    sift_f2as_attr_number(r: *mut expr::F2AsAttrNumber) => {
        r.number = i32::from(pg::get_attnum(r.relation, r.name));
    };
    sift_f2as_catalog_name(r: *mut expr::F2AsCatalogName) => {
        r.result = match r.kind {
            0 => pg::get_rel_name(r.oid).cast(),
            1 => pg::get_attname(r.oid, r.number as i16, false).cast(),
            2 => pg::quote_identifier(r.input.cast()).cast_mut().cast(),
            3 => pg::quote_qualified_identifier(pg::get_namespace_name(pg::get_rel_namespace(r.oid)), pg::get_rel_name(r.oid)).cast(),
            _ => pg::quote_literal_cstr(r.input.cast()).cast(),
        };
    };
    sift_f2as_col_type(r: *mut expr::F2AsColType) => {
        r.column_type = u32::from(sift_pg_runtime::root::col::types::sift_col_type_of_oid(r.type_id));
    };
    sift_f2as_make_var(r: *mut expr::F2AsMakeVar) => {
        r.variable = pg::makeVar(1, r.attribute as i16, r.type_id, r.typmod, r.collation, 0).cast();
    };
    sift_f2as_null_test(r: *mut expr::F2AsNullTest) => {
        let nt = pg::palloc0(core::mem::size_of::<pg::NullTest>()).cast::<pg::NullTest>();
        (*nt).xpr.type_ = pg::NodeTag::T_NullTest;
        (*nt).arg = r.argument.cast();
        (*nt).nulltesttype = if r.is_null { pg::NullTestType::IS_NULL } else { pg::NullTestType::IS_NOT_NULL };
        (*nt).location = -1;
        r.test = nt.cast();
    };
    sift_f2as_relabel(r: *mut expr::F2AsRelabel) => {
        r.result = pg::makeRelabelType(r.argument.cast(), r.type_id, -1, r.collation, pg::CoercionForm::COERCE_IMPLICIT_CAST).cast();
    };
    sift_f2as_op_clause(r: *mut expr::F2AsOpClause) => {
        r.clause = pg::make_opclause(r.operator, pg::BOOLOID, false, r.left.cast(), r.right.cast(), 0, r.collation).cast();
    };
    sift_f2as_bool_not(r: *mut expr::F2AsBoolNot) => {
        let l = pg::lappend(ptr::null_mut(), r.expression.cast());
        r.result = pg::makeBoolExpr(pg::BoolExprType::NOT_EXPR, l, -1).cast();
    };
    sift_f2as_scalar_array(r: *mut expr::F2AsScalarArray) => {
        let sa = pg::palloc0(core::mem::size_of::<pg::ScalarArrayOpExpr>()).cast::<pg::ScalarArrayOpExpr>();
        (*sa).xpr.type_ = pg::NodeTag::T_ScalarArrayOpExpr;
        (*sa).opno = r.operator;
        (*sa).opfuncid = pg::get_opcode(r.operator);
        (*sa).useOr = r.use_or;
        (*sa).inputcollid = r.collation;
        let l = pg::lappend(ptr::null_mut(), r.left.cast());
        (*sa).args = pg::lappend(l, r.right.cast());
        (*sa).location = -1;
        r.expression = sa.cast();
    };
    sift_f2as_implied(r: *mut expr::F2AsImplied) => {
        let l = pg::lappend(ptr::null_mut(), r.predicate.cast());
        r.implied = pg::predicate_implied_by(l, r.clauses.cast(), false);
    };
    sift_f2as_immutable(r: *mut expr::F2AsImmutable) => {
        r.immutable = !pg::contain_var_clause(r.expression.cast())
            && !pg::contain_volatile_functions(r.expression.cast())
            && !pg::contain_subplans(r.expression.cast());
    };
    sift_f2as_varattnos(r: *mut expr::F2AsVarattnos) => {
        pg::pull_varattnos(r.expression.cast(), 1, r.attributes.cast());
    };
    sift_f2as_mutate(r: *mut expr::F2AsMutate) => {
        let mut ctx = F2AsDpredCtx { attno: r.attribute as i16, vartype: r.type_id, collid: r.collation, typmod: r.typmod };
        r.result = f2as_dpred_mut(r.node.cast(), (&raw mut ctx).cast()).cast();
    };
    sift_f2as_init_expr(r: *mut expr::F2AsInitExpr) => {
        r.state = pg::ExecInitExpr(r.expression.cast(), ptr::null_mut()).cast();
    };
    sift_f2as_eval_expr(r: *mut expr::F2AsEvalExpr) => {
        r.datum = if r.use_context {
            pg::ExecEvalExprSwitchContext(r.state.cast(), r.context.cast(), &mut r.is_null)
        } else {
            pg::ExecEvalExpr(r.state.cast(), r.context.cast(), &mut r.is_null)
        } as u64;
    };
    sift_f2as_create_context(r: *mut expr::F2AsCreateContext) => {
        let ec = pg::CreateStandaloneExprContext();
        let pli = pg::makeParamList(1);
        *(*pli).params.as_mut_ptr() = pg::ParamExternData { value: 0, isnull: true, pflags: PARAM_FLAG_CONST, ptype: r.type_id };
        (*ec).ecxt_param_list_info = pli;
        r.context = ec.cast();
        r.params = pli.cast();
    };
    sift_f2as_reset_context(r: *mut expr::F2AsResetContext) => {
        if r.free_context {
            pg::FreeExprContext(r.context.cast(), true);
        } else {
            pg::ResetExprContext(r.context.cast());
        }
    };
    sift_f2as_shape_test(r: *mut expr::F2AsShapeTest) => {
        let mut t = core::mem::MaybeUninit::<sift_pg_core::sys::root::col::abi::SiftColWTest>::zeroed();
        let mut alt = [ptr::null(); 2];
        let mut n = [0 as c_int; 2];
        sift_pg_runtime::root::col::shape::sift_col_shape_test(
            r.column.cast(), r.type_id, r.strategy, r.datum as usize, mcxt::mcxt_current(), t.as_mut_ptr(),
        );
        r.alternatives = sift_pg_runtime::root::col::shape::sift_colw_alts(t.as_ptr(), alt.as_mut_ptr(), n.as_mut_ptr());
        r.predicates = alt[0].cast_mut().cast();
        r.count = n[0];
    };
    sift_f2as_zone_empty(r: *mut expr::F2AsZoneEmpty) => {
        let view = &*r.view.cast::<sift_pg_col::host::types::card::SiftCardStatsView>();
        let zone_of = |col: u32| -> sift_abi::ffi::CSiftCardZone {
            if !view.col_zones.is_null() {
                if let Some(ensure) = view.ensure_col {
                    ensure(view, col);
                }
                let cz = *view.col_zones.add(col as usize);
                if !cz.is_null() { *cz.add(r.sample as usize) } else { sift_abi::ffi::CSiftCardZone { min: i64::MIN, max: i64::MAX, nnull: 0, flags: 0 } }
            } else {
                *view.sample_zones.add((col as usize) * (view.n_sample as usize) + (r.sample as usize))
            }
        };
        let (z, h) = (zone_of(r.index as u32), zone_of(r.column as u32));
        let zn = sift_pg_f2_storage::storage::abi::SiftZone { min_bits: z.min as u64, max_bits: z.max as u64, nnull: z.nnull, flags: 0 };
        let nrows = u32::from((*view.sample.add(r.sample as usize)).nrows);
        r.empty = z.nnull <= h.nnull
            && sift_pg_f2_storage::storage::l0::zone_verdict::sift_f2_zone_verdict(r.predicates.cast(), r.spec.cast(), &zn, nrows, false, ptr::null_mut()) as i32 == 0;
    };
    sift_f2as_card_view(r: *mut expr::F2AsCardView) => {
        r.view = crate::stats::card_mstats::card::sift_f2_agg_card_view(r.relid, r.required).cast_mut().cast();
    };
    sift_f2as_init_input(r: *mut expr::F2AsInitInput) => {
        sift_pg_agg_plan::plan::expr::lower::sift_agg_input_init_rel(r.input.cast(), r.relation);
    };
    sift_f2as_time_bound(r: *mut expr::F2AsTimeBound) => {
        r.valid = sift_pg_agg_plan::plan::qual::scan_bounds::sift_agg_time_bound_of(
            PgRef::from_raw(r.expression.cast()),
            SIFT_AGG_BQ_RELID,
            PgRef::from_raw(r.spec.cast()),
            (!r.bound.is_null()).then(|| &mut *r.bound.cast()),
        );
    };
    sift_f2as_eval_const(r: *mut expr::F2AsEvalConst) => {
        let mut cb_eb = SiftErrBuf::zero();
        let st = sift_f2as_cb_eval_const(r.spec.cast(), r.expression.cast(), &mut r.datum, &mut r.is_null, &mut r.valid, &mut cb_eb);
        if !st.is_ok() {
            externs::sift_pg_raise_status(ptr::null_mut(), st, &cb_eb);
        }
    };
    sift_f2as_json_member(r: *mut expr::F2AsJsonMember) => {
        let (mut doc, mut key) = (ptr::null(), ptr::null());
        r.valid = sift_pg_agg_plan::plan::qual::exports::sift_agg_json_member(
            PgRef::from_raw(r.expression.cast()),
            r.text_output,
            Some(&mut doc),
            Some(&mut key),
        );
        r.document = doc.cast_mut().cast();
        r.key = key.cast_mut().cast();
    };
    sift_f2as_member_col(r: *mut expr::F2AsMemberCol) => {
        let col = sift_pg_f2_scope::scope::unnest::run::host::sift_agg_member_col(&*r.spec.cast(), r.column);
        r.attribute = i32::from(col.attno);
        r.type_id = col.typid;
        r.jsonb_cast = col.jsonb_cast;
        let jmembers = (*r.spec.cast::<sift_pg_agg_exec::abi::spec::CSiftAggSpec>()).jmembers;
        let entry = sys::pg_list_nth_ptr::<pg::List>(jmembers.cast(), (col.jmember - 1) as usize).unwrap_or(ptr::null_mut());
        let mut path = pg::list_copy_tail(entry, 3);
        let len = sys::pg_list_len(path.cast());
        if len > 0 {
            if let Some(last) = sys::pg_list_nth_ptr::<pg::Node>(path.cast(), len - 1) {
                if (*last).type_ == pg::NodeTag::T_Const {
                    path = pg::list_truncate(path, (len - 1) as c_int);
                }
            }
        }
        r.path = path.cast();
    };
    sift_f2as_json_keys(r: *mut expr::F2AsJsonKeys) => {
        sift_pg_agg_plan::plan::qual::exports::sift_agg_json_append_scankeys(
            sift_pg_base::pg::borrow::PgListRef::from_raw(r.spec.cast()),
            r.count,
            true,
            PgRef::from_raw(r.keys.cast()),
            Some(&mut r.index),
        );
    };
    sift_f2as_col_preds(r: *mut expr::F2AsColPreds) => {
        let ck = r.keys.cast::<sift_pg_col::host::types::CColKeys>();
        r.valid = sift_pg_col::am::index_api::sift_col_key_preds(r.spec.cast(), r.count, ck, r.predicates.cast());
        r.recheck = (*ck).recheck;
        r.lanes = if r.valid {
            let keep = sift_pg_table::col_am::preds::sift_col_preds_keep(r.predicates.cast(), r.count);
            crate::source::pred::eval::sift_f2_net_lane_preds((*ck).defs, r.predicates.cast(), keep)
        } else {
            0
        };
    };
    sift_f2as_or_consts(r: *mut expr::F2AsOrConsts) => {
        let mut vals: *mut usize = ptr::null_mut();
        r.column = sift_pg_col::am::index_api::sift_col_or_consts(r.expression.as_ref(), Some(&mut r.type_id), Some(&mut vals), Some(&mut r.count)).cast_mut().cast();
        r.values = vals.cast();
    };
    sift_f2as_parse_scope(r: *mut expr::F2AsParseScope) => {
        let mut err_p: *const c_char = ptr::null();
        r.scope = sift_pg_agg_plan::plan::pb::exports::sift_scope_parse(PgRef::from_raw(r.input.cast()), Some(&mut err_p)).cast();
        if !r.error.is_null() {
            *r.error.cast::<*const c_char>() = err_p;
        }
    };
    sift_f2as_schema_create(r: *mut expr::F2AsSchemaCreate) => {
        let mut eb = SiftErrBuf::zero();
        let s = sift_pg_table::col::api::sift_rs_cschema_create(r.relation.cast(), r.options.cast(), r.count, &mut eb);
        if s.is_null() {
            let (st, raise_eb) = {
                let msg = eb.msg_str().to_owned();
                let mut re = SiftErrBuf::zero();
                let se = sift_host::SiftError::host_sqlstate(pg::ERRCODE_INVALID_PARAMETER_VALUE as u32, msg);
                se.write_text_to_buf(&mut re);
                (se.status(), re)
            };
            externs::sift_pg_raise_status(ptr::null_mut(), st, &raise_eb);
        }
        r.schema = s.cast();
    };
    sift_f2as_policy(r: *mut expr::F2AsPolicy) => {
        r.policy = sift_pg_core::codec_policy::sift_cc_policy_for_columns(r.relation.cast(), r.schema.cast(), r.count, r.keys.cast(), r.options.cast()).cast_mut().cast();
    };
    sift_f2as_kll(r: *mut expr::F2AsKll) => {
        let mut ba = core::mem::MaybeUninit::<sift_pg_col::am::index_options::CSiftColRel>::zeroed();
        (*ba.as_mut_ptr()).first = r.options.cast();
        sift_pg_col::f2::kll::sift_f2_kll_validate(r.columns.cast());
        sift_pg_col::f2::kll::sift_f2_kll_columns(r.relation, ba.as_ptr().cast(), r.columns.cast(), r.settings.cast());
    };
    sift_f2as_skip_decl(r: *mut expr::F2AsSkipDecl) => {
        r.count = u32::from(sift_pg_f2_storage::storage::part::skip_build::sift_skip_decl_take(r.declaration.cast()));
    };
    sift_f2as_proj_columns(r: *mut expr::F2AsProjColumns) => {
        *r.columns.cast::<sift_pg_f2_scope_maint::preagg::proj_build::SiftProjColumnsC>() =
            sift_pg_f2_scope_maint::preagg::proj_build::sift_proj_columns_of_store(&*r.store.cast(), &*r.spec.cast());
    };
    sift_f2as_part_spec(r: *mut expr::F2AsPartSpec) => {
        sift_pg_f2_scope_maint::preagg::proj_build::sift_proj_part_spec(&*r.store.cast(), &*r.part.cast(), &*r.spec.cast(), &mut *r.columns.cast());
    };
    sift_f2as_row_dead(r: *mut expr::F2AsRowDead) => {
        let dv = r.scan.cast::<sift_pg_f2_storage::storage::store::op_dispatch::CSiftPendDelIndex>();
        let pend = r.part.cast::<sift_pg_f2_storage::storage::store::op_dispatch::CSiftPendDelIndex>();
        r.dead = sift_pg_f2_storage::storage::store::op_dispatch::pdel_has(dv.as_ref(), r.tid)
            || sift_pg_f2_storage::storage::store::op_dispatch::pdel_has(pend.as_ref(), r.tid);
    };
    sift_f2as_read_open(r: *mut expr::F2AsReadOpen) => {
        r.reader = sift_pg_f2_storage::storage::root::stor::proj_scan::sift_proj_read_open(r.store.cast(), r.part.cast(), 1).cast();
    };
    sift_f2as_cursor_open(r: *mut expr::F2AsCursorOpen) => {
        r.cursor = sift_pg_f2_storage::storage::build::proj::sift_proj_cursor_on(r.reader.cast(), r.spec.cast(), false).cast();
    };
    sift_f2as_cursor_next(r: *mut expr::F2AsCursorNext) => {
        r.found = sift_pg_f2_storage::storage::build::proj::sift_proj_cursor_next(r.cursor.cast(), (&raw mut r.rows).cast(), &mut r.count);
    };
    sift_f2as_cursor_seek(r: *mut expr::F2AsCursorSeek) => {
        r.found = sift_pg_f2_storage::storage::build::proj::sift_proj_cursor_seek(r.cursor.cast(), r.key.cast(), r.position.cast());
    };
    sift_f2as_cursor_close(r: *mut expr::F2AsCursorClose) => {
        sift_pg_f2_storage::storage::build::proj::sift_proj_cursor_close(r.cursor.cast());
    };
    sift_f2as_seek_prepare(r: *mut expr::F2AsSeekPrepare) => {
        r.count = sift_pg_agg_exec::f2::proj_pred::sift_agg_proj_seek_prepare(r.spec.cast(), r.relation.cast(), r.predicates.cast(), r.length, r.keys.cast(), (&raw mut r.result).cast());
    };
    sift_f2as_proj_choose(r: *mut expr::F2AsProjChoose) => {
        *r.choice.cast::<sift_pg_agg_exec::f2::proj::CSiftAggProjChoice>() =
            crate::proj::ctx_key::sift_agg_proj_ctx_choose(r.context.cast::<crate::proj::ctx_key::CSiftAggProjCtx>().as_ref(), r.spec.cast::<sift_pg_agg_exec::f2::proj::CSiftAggProjQuery>().as_ref());
    };
    sift_f2as_served_gens(r: *mut expr::F2AsServedGens) => {
        r.generations = crate::proj::ctx_key::sift_agg_proj_served_gens(r.context.cast::<crate::proj::ctx_key::CSiftAggProjCtx>().as_ref(), r.choice.cast::<crate::proj::ctx_key::CSiftAggProjSource>().as_ref(), Some(&mut r.count)).cast();
    };
    sift_f2as_derived_spec(r: *mut expr::F2AsDerivedSpec) => {
        r.valid = sift_pg_f2_storage::storage::root::stor::proj::sift_derived_proj_spec(r.relation, r.base.cast(), r.spec.cast(), r.options.cast(), false);
    };
    sift_f2as_note_unusable(r: *mut expr::F2AsNoteUnusable) => {
        sift_pg_f2_scope_maint::preagg::derived_maint_api::inspect::sift_derived_note_unusable(r.relation, r.base.cast(), r.reason.cast(), c"sift_proj".as_ptr());
    };
    sift_f2as_quarantine_guard(r: *mut expr::F2AsQuarantineGuard) => {
        r.allowed = sift_f2as_cb_qguard(r.relation, r.callback.cast(), r.state.cast(), r.message);
    };
    sift_f2as_derived_base(r: *mut expr::F2AsDerivedBase) => {
        ptr::write(
            r.base.cast(),
            sift_pg_f2_scope_maint::preagg::pdl::derived_bind::sift_derived_base_of(&*r.relation, &*r.spec.cast(), &*r.ledger.cast(), PgRef::from_raw(r.context.cast())),
        );
    };
    sift_f2as_horizon_guard(r: *mut expr::F2AsHorizonGuard) => {
        if r.release {
            sift_pg_runtime::crt::horizon::sift_horizon_read_unguard(r.relation, r.guarded);
        } else {
            r.guarded = sift_pg_runtime::crt::horizon::sift_horizon_read_guard(r.relation);
        }
    };
    sift_f2as_refuse_candidate(r: *mut expr::F2AsRefuseCandidate) => {
        sift_pg_agg_plan::plan::pb::exports::sift_agg_arm_candidate_refused(
            PgRef::from_raw(c"sift_proj".as_ptr()),
            r.context.cast::<sift_f2_agg::preagg_abi_types::CSiftRefusalCandidate>().as_ref(),
            AGG_REFUSE_PREDICATE,
            PgRef::from_raw(r.candidate.cast()),
            false,
        );
    };
    sift_f2as_quarantine_planned(r: *mut expr::F2AsQuarantinePlanned) => {
        sift_pg_agg_plan_cold::plan::quarantine::orch::sift_quarantine_planned(r.relation);
    };
    sift_f2as_quarantined(r: *mut expr::F2AsQuarantined) => {
        r.quarantined = sift_pg_agg_plan_cold::plan::maint::entry::sift_index_quarantined(r.relation);
    };
    sift_f2as_explain(r: *mut expr::F2AsExplain) => {
        pg::ExplainPropertyText(c"Derived Index".as_ptr(), r.name, r.state.cast());
        pg::ExplainPropertyInteger(c"Projection Parts Used".as_ptr(), ptr::null(), i64::from(r.parts), r.state.cast());
    };
    sift_f2as_advice(r: *mut expr::F2AsAdvice) => {
        sift_pg_agg_exec::group::cube_approx::sift_stats_index_advice(r.relid, c"sorted_projection_missing".as_ptr(), r.rows, r.reason.cast());
    };
    sift_f2as_prune(r: *mut expr::F2AsPrune) => {
        r.verdict = sift_pg_f2_storage::storage::store::scan_rows::sift_store_granule_prune(r.store.cast(), r.granule, false, r.predicates.cast(), r.context.cast());
    };
    sift_f2as_answered(r: *mut expr::F2AsAnswered) => {
        r.answered = sift_pg_f2_storage::storage::store::scan::sift_store_granule_answered(&mut *r.store.cast(), r.granule);
    };
    sift_f2as_raise_error(r: *mut expr::F2AsRaiseError) => {
        let (st, raise_eb) = {
            let msg = sift_pg_base::cstr::cstr_lossy(r.message).into_owned();
            let mut se = sift_host::SiftError::host_sqlstate(r.code as u32, msg);
            if !r.hint.is_null() {
                se = se.with_hint(sift_pg_base::cstr::cstr_lossy(r.hint).into_owned());
            }
            let mut re = SiftErrBuf::zero();
            se.write_text_to_buf(&mut re);
            (se.status(), re)
        };
        externs::sift_pg_raise_status(ptr::null_mut(), st, &raise_eb);
    };
    sift_f2as_corrupt(r: *mut expr::F2AsCorrupt) => {
        let mut cb_eb = SiftErrBuf::zero();
        let st = sift_f2as_cb_corrupt(r.relation, r.segment, r.message, &mut cb_eb);
        if !st.is_ok() {
            externs::sift_pg_raise_status(ptr::null_mut(), st, &cb_eb);
        }
    };
    sift_f2as_invariant(r: *mut expr::F2AsInvariant) => {
        let (st, raise_eb) = {
            let msg = sift_pg_base::cstr::cstr_lossy(r.message).into_owned();
            let se = sift_host::SiftError::invariant(msg);
            let mut re = SiftErrBuf::zero();
            se.write_text_to_buf(&mut re);
            (se.status(), re)
        };
        externs::sift_pg_raise_status(ptr::null_mut(), st, &raise_eb);
    };
    sift_f2as_filter_action(r: *mut expr::F2AsFilterAction) => {
        r.accepted = sift_f2as_cb_filter(r.callback.cast(), r.context.cast(), r.filter.cast());
    };
    sift_f2as_invoke(r: *mut expr::F2AsInvoke) => sift_f2as_cb_invoke(r.callback.cast(), r.context.cast());
    sift_f2as_recheck(r: *mut expr::F2AsRecheck) => {
        r.accepted = r.callback.is_some_and(|f| f(r.context, r.tid));
    };
    sift_f2as_consume(r: *mut expr::F2AsConsume) => sift_f2as_cb_consume(r.callback.cast(), r.context.cast(), r.row.cast());
    sift_f2as_sink(r: *mut expr::F2AsSink) => {
        r.accepted = sift_f2as_cb_sink(r.callback.cast(), r.context.cast(), r.part.cast(), r.last, r.result.cast());
    };
    sift_f2as_compare(r: *mut expr::F2AsCompare) => {
        r.matched = sift_f2as_cb_cmp(r.callback.cast(), r.context.cast(), r.left.cast(), r.right.cast());
    };
    sift_f2as_lookup(r: *mut expr::F2AsLookup) => {
        r.result = sift_f2as_cb_lookup(r.callback.cast(), r.context.cast(), r.key, r.index).cast_mut().cast();
    };
    sift_f2as_row(r: *mut expr::F2AsRow) => sift_f2as_cb_row(r.callback.cast(), r.context.cast(), r.tid, r.row.cast());
}

f2as_read! {
    sift_f2as_attr_info(r: *mut expr::F2AsAttrInfo) => {
        let desc = r.descriptor.cast::<pg::TupleDescData>();
        let a = pg::TupleDescAttr(desc, r.index as usize);
        r.type_id = (*a).atttypid;
        r.typmod = (*a).atttypmod;
        r.dimensions = i32::from((*a).attndims);
        r.length = i32::from((*a).attlen);
        r.by_value = (*a).attbyval;
        r.dropped = (*a).attisdropped;
        r.name = (*a).attname.data.as_mut_ptr();
        r.attribute = a.cast();
        r.columns = (*desc).natts;
    };
    sift_f2as_stat_add(r: *mut expr::F2AsStatAdd) => sift_pg_agg_plan::plan::bridge::support::sift_stat_add(r.statistic, r.amount);
    sift_f2as_scan_stat(r: *mut expr::F2AsScanStat) => {
        if r.statistic == 5 {
            sift_pg_agg_plan::plan::bridge::support::sift_stat_add(SIFT_STAT_ROWS_DIRTY, r.amount as i64);
        } else {
            #[cfg(feature = "testing")]
            match r.statistic {
                0 => sift_f2_scan_stats[1] += r.amount as i64,
                1 => sift_f2_scan_stats[2] += r.amount as i64,
                2 => sift_f2_scan_stats[7] += 1,
                3 => sift_f2_scan_stats[8] += r.amount as i64,
                4 => sift_f2_scan_stats[10] += r.amount as i64,
                _ => {}
            }
        }
    };
    sift_f2as_costs(r: *mut expr::F2AsCosts) => {
        r.sequential_page = pg::seq_page_cost;
        r.random_page = pg::random_page_cost;
        r.cpu_tuple = pg::cpu_tuple_cost;
        r.cpu_operator = pg::cpu_operator_cost;
        r.work_mem = pg::work_mem as u64;
        r.budget = sift_pg_runtime::crt::memtrack::sift_mem_raw_bytes(0) as u64;
        r.max_scale = sift_pg_base::c::limit_of(c"int_digits", 18) as i32;
        r.max_keys = sift_pg_base::c::limit_of(c"key_order_cols", SIFT_KEY_ORDER_MAX as i64) as i32;
        r.rest_sink = (f2as_rest_sink_cb as *const ()).cast_mut().cast();
        r.pick_projection = (f2as_proj_pick_cb as *const ()).cast_mut().cast();
        r.projection_source = (f2as_proj_src_cb as *const ()).cast_mut().cast();
    };
    sift_f2as_index_cost(r: *mut expr::F2AsIndexCost) => r.cpu_index_tuple = pg::cpu_index_tuple_cost;
    sift_f2as_scan_bound(r: *mut expr::F2AsScanBound) => {
        r.index = if r.first {
            sift_pg_f2_storage::storage::build::scan::sift_f2_first_reaching(r.scan.cast(), r.bound)
        } else {
            sift_pg_f2_storage::storage::build::scan::sift_f2_last_overlapping(r.scan.cast(), r.count, r.bound)
        };
    };
    sift_f2as_select_entry(r: *mut expr::F2AsSelectEntry) => {
        r.selected = sift_pg_f2_storage::storage::build::scan::sift_f2_select_entry(r.entry.cast(), r.view.cast(), r.keys.cast(), r.time.cast(), r.window.cast());
    };
    sift_f2as_entry_time(r: *mut expr::F2AsEntryTime) => {
        r.matches = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_entry_meets_time(r.entry.cast(), r.window.cast());
    };
    sift_f2as_part_time(r: *mut expr::F2AsPartTime) => {
        r.matches = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_part_meets_time(r.part.cast(), r.window.cast());
    };
    sift_f2as_part_overlap(r: *mut expr::F2AsPartOverlap) => {
        r.overlaps = sift_pg_f2_storage::storage::part::prune::sift_f2_part_overlaps(r.part.cast(), r.keys.cast());
    };
    sift_f2as_bounds_wanted(r: *mut expr::F2AsBoundsWanted) => {
        let sig = sift_pg_f2_storage::storage::root::entry::sift_f2_spec_key_sig(r.spec.cast());
        r.wanted = sift_pg_f2_storage::storage::part::prune::time_bounds::sift_f2_l0_bounds_wanted(r.bounds.cast(), r.keys.cast(), r.window.cast(), sig);
    };
    sift_f2as_fetch_attr(r: *mut expr::F2AsFetchAttr) => {
        r.datum = pg::fetch_att(r.tuple.cast(), true, r.attribute) as u64;
    };
    sift_f2as_node_info(r: *mut expr::F2AsNodeInfo) => {
        if !r.node.is_null() {
            let n = r.node.cast::<pg::Node>();
            let t = (*n).type_;
            r.kind = match t {
                pg::NodeTag::T_OpExpr => 1,
                pg::NodeTag::T_FuncExpr => 2,
                pg::NodeTag::T_Var => 3,
                pg::NodeTag::T_Const => 4,
                pg::NodeTag::T_BoolExpr if (*n.cast::<pg::BoolExpr>()).boolop == pg::BoolExprType::OR_EXPR => 5,
                pg::NodeTag::T_BoolExpr if (*n.cast::<pg::BoolExpr>()).boolop == pg::BoolExprType::AND_EXPR => 6,
                pg::NodeTag::T_NullTest => 7,
                pg::NodeTag::T_ScalarArrayOpExpr => 8,
                pg::NodeTag::T_CaseExpr => 9,
                pg::NodeTag::T_CoerceViaIO => 10,
                pg::NodeTag::T_CustomPath => 11,
                _ => 0,
            };
            match r.kind {
                1 => {
                    let o = &*n.cast::<pg::OpExpr>();
                    r.identifier = o.opno;
                    r.metadata = o.inputcollid;
                    r.arguments = o.args.cast();
                }
                2 => {
                    let f = &*n.cast::<pg::FuncExpr>();
                    r.identifier = f.funcid;
                    r.metadata = f.funcresulttype;
                    r.arguments = f.args.cast();
                }
                3 => {
                    let v = &*n.cast::<pg::Var>();
                    r.identifier = v.varno as u32;
                    r.attribute = i32::from(v.varattno);
                    r.metadata = v.varlevelsup;
                    r.type_id = v.vartype;
                    r.collation = v.varcollid;
                }
                4 => {
                    let c = &*n.cast::<pg::Const>();
                    r.identifier = c.consttype;
                    r.is_null = c.constisnull;
                    r.datum = c.constvalue as u64;
                }
                5 | 6 => r.arguments = (*n.cast::<pg::BoolExpr>()).args.cast(),
                7 => {
                    let nt = &*n.cast::<pg::NullTest>();
                    r.arguments = nt.arg.cast();
                    r.is_null = nt.nulltesttype == pg::NullTestType::IS_NULL;
                }
                8 => {
                    let sa = &*n.cast::<pg::ScalarArrayOpExpr>();
                    r.identifier = sa.opno;
                    r.metadata = sa.inputcollid;
                    r.arguments = sa.args.cast();
                }
                9 => {
                    let ce = &*n.cast::<pg::CaseExpr>();
                    r.arguments = ce.arg.cast();
                    r.cases = ce.args.cast();
                    r.default_result = ce.defresult.cast();
                    if sys::pg_list_len(ce.args.cast()) == 1 {
                        if let Some(cw) = sys::pg_list_nth_ptr::<pg::CaseWhen>(ce.args.cast(), 0) {
                            r.condition = (*cw).expr.cast();
                            r.result = (*cw).result.cast();
                        }
                    }
                }
                10 => {
                    let cv = &*n.cast::<pg::CoerceViaIO>();
                    r.identifier = cv.resulttype;
                    r.arguments = cv.arg.cast();
                }
                11 => r.arguments = (*n.cast::<pg::CustomPath>()).methods.cast_mut().cast(),
                _ => {}
            }
        }
    };
    sift_f2as_rel_info(r: *mut expr::F2AsRelInfo) => {
        let rel = &*r.relation.cast::<pg::RelOptInfo>();
        r.indexes = rel.indexlist.cast();
        r.paths = rel.pathlist.cast();
        r.restrictions = rel.baserestrictinfo.cast();
        r.relid = rel.relid;
        r.rows = rel.rows;
    };
    sift_f2as_index_info(r: *mut expr::F2AsIndexInfo) => {
        let ix = &*r.index.cast::<pg::IndexOptInfo>();
        r.oid = ix.indexoid;
        r.access_method = ix.relam;
        r.hypothetical = ix.hypothetical;
        r.no_predicate = ix.indpred.is_null();
        r.predicate_ok = r.no_predicate || ix.predOK;
        r.columns = ix.ncolumns;
        r.keys = ix.indexkeys.cast();
    };
    sift_f2as_planner_keys(r: *mut expr::F2AsPlannerKeys) => {
        let rt = &*r.root.cast::<pg::PlannerInfo>();
        r.pathkeys = rt.query_pathkeys.cast();
        r.limit = (*rt.parse).limitCount.cast();
        r.offset = (*rt.parse).limitOffset.cast();
    };
    sift_f2as_path_key(r: *mut expr::F2AsPathKey) => {
        let pk = &*r.key.cast::<pg::PathKey>();
        let ec = &*pk.pk_eclass;
        r.members = ec.ec_members.cast();
        r.collation = ec.ec_collation;
        r.family = pk.pk_opfamily;
        r.descending = sys::version::pathkey_descending(pk);
        r.nulls_first = pk.pk_nulls_first;
        r.expression = sys::pg_list_nth_ptr::<pg::EquivalenceMember>(ec.ec_members.cast(), 0)
            .map_or(ptr::null_mut(), |em| (*em).em_expr.cast());
    };
    sift_f2as_restriction(r: *mut expr::F2AsRestriction) => {
        r.clause = (*r.restriction.cast::<pg::RestrictInfo>()).clause.cast();
    };
    sift_f2as_string_value(r: *mut expr::F2AsStringValue) => {
        r.value = sys::pg_str_value(r.node.cast()).cast();
    };
}
