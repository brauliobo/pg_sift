use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
macro_rules! request {
 ($name:ident, $($field:ident: $ty:ty),+) => {
 #[repr(C)]
 #[derive(Default,Copy,Clone,Debug)]
 pub(crate) struct $name { $(pub(crate) $field: $ty,)+ }
 };
}
request!(F2AsTupleDesc, descriptor: *mut sift_abi::PgTupleDesc, columns: i32);
request!(F2AsTupleEntry, descriptor: *mut sift_abi::PgTupleDesc, attribute: i32, name: *mut core::ffi::c_char, type_id: u32, typmod: i32, dimensions: i32);
request!(F2AsTupleFinalize, descriptor: *mut sift_abi::PgTupleDesc);
request!(F2AsSlotCreate, slot: *mut sift_abi::HostSlot, descriptor: *mut sift_abi::PgTupleDesc, minimal: bool);
request!(F2AsSlotDrop, slot: *mut sift_abi::HostSlot);
request!(F2AsSlotAction, action: i32, slot: *mut sift_abi::HostSlot, source: *mut u8);
request!(F2AsSlotCopy, tuple: *mut u8, slot: *mut sift_abi::HostSlot);
request!(F2AsSlotAttr, datum: u64, slot: *mut sift_abi::HostSlot, attribute: i32, is_null: bool);
request!(F2AsTupleForm, tuple: *mut u8, is_index: bool, descriptor: *mut sift_abi::PgTupleDesc, values: *mut u64, nulls: *mut bool);
request!(F2AsTupleFree, tuple: *mut u8);
request!(F2AsSlotInfo, slot: *mut sift_abi::HostSlot, descriptor: *mut sift_abi::PgTupleDesc, values: *mut u64, nulls: *mut bool, columns: i32);
request!(F2AsAttrInfo, descriptor: *mut sift_abi::PgTupleDesc, index: i32, type_id: u32, typmod: i32, dimensions: i32, length: i32, by_value: bool, dropped: bool, name: *mut core::ffi::c_char, attribute: *mut u8, columns: i32);
request!(F2AsSortBegin, sort: *mut u8, descriptor: *mut sift_abi::PgTupleDesc, keys: i32, attributes: *mut u8, operators: *mut u8, collations: *mut u8, nulls_first: *mut u8, work_mem: i32);
request!(F2AsSortPut, sort: *mut u8, slot: *mut sift_abi::HostSlot);
request!(F2AsSortGet, found: bool, sort: *mut u8, forward: bool, slot: *mut sift_abi::HostSlot);
request!(F2AsSortAction, action: i32, sort: *mut u8);
request!(F2AsIndexScan, index: *mut sift_abi::HostRel, keys: i32, order_by: i32, scan: *mut u8);
request!(F2AsIossTake, taken: bool, scan: *mut u8, visible: bool, covered: bool, data: *mut u8);
request!(F2AsSnapshot, snapshot: *mut sift_abi::HostSnap, mvcc: bool, snapshot_cid: u32, current_cid: u32, serializable: bool, has_active: bool, active: *mut u8, conflict: bool, relation: *mut sift_abi::HostRel);
request!(F2AsVisibility, status: u32, relation: *mut sift_abi::HostRel, block: u32, buffer: *mut u8);
request!(F2AsStatAdd, statistic: i32, amount: i64);
request!(F2AsScanStat, statistic: i32, amount: u64);
request!(F2AsCosts, sequential_page: f64, random_page: f64, cpu_tuple: f64, cpu_operator: f64, work_mem: u64, budget: u64, max_scale: i32, max_keys: i32, next_part: *mut u8, rest_sink: *mut u8, pick_projection: *mut u8, projection_source: *mut u8, path_methods: *mut u8);
request!(F2AsIndexCost, cpu_index_tuple: f64);
request!(F2AsScanCount, scan: *mut u8);
request!(F2AsScanCollect, scan: *mut u8, batch: *mut u8);
request!(F2AsEmitTid, scan: *mut u8, batch: *mut u8, tid: u64);
request!(F2AsScanAppend, result: i32, scan: *mut u8, count: i32);
request!(F2AsScanPlan, plan: *mut u8, scan: *mut u8, key: *mut u8);
request!(F2AsScanBound, index: i32, first: bool, scan: *mut u8, bound: *mut u8, count: i32);
request!(F2AsSelectEntry, selected: bool, entry: *mut u8, view: *mut u8, keys: *mut u8, time: *mut c_void, window: *mut u8);
request!(F2AsEntryTime, matches: bool, entry: *mut u8, window: *mut u8);
request!(F2AsPartTime, matches: bool, part: *mut u8, window: *mut u8);
request!(F2AsPartOverlap, overlaps: bool, part: *mut u8, keys: *mut u8);
request!(F2AsPartWanted, wanted: bool, part: *mut u8, keys: *mut u8, window: *mut u8);
request!(F2AsSlabWanted, wanted: bool, slab: *mut u8, keys: *mut u8, window: *mut u8, spec: *mut u8);
request!(F2AsBoundsWanted, wanted: bool, bounds: *mut u8, keys: *mut u8, window: *mut u8, spec: *mut u8);
request!(F2AsKeySet, valid: bool, relation: *mut sift_abi::HostRel, spec: *mut u8, predicates: *mut sift_abi::PgList, count: i32, keys: *mut u8);
request!(F2AsKeyUnion, dest: *mut u8, left: *mut sift_abi::PgNode, right: *mut sift_abi::PgNode, spec: *mut u8);
request!(F2AsTimeWindow, valid: bool, spec: *mut u8, predicates: *mut sift_abi::PgList, count: i32, window: *mut u8);
request!(F2AsKeyPlan, relation: *mut sift_abi::HostRel, spec: *mut u8, predicates: *mut sift_abi::PgList, count: i32, keys: *mut u8, plan: *mut u8);
request!(F2AsRelKeySpec, valid: bool, relation: *mut sift_abi::HostRel, spec: *mut u8);
request!(F2AsRowBound, plan: *mut u8, key: *mut u8, operator: u32, value: *mut u8, count: i32);
request!(F2AsBuildKeys, plan: *mut u8, predicates: *mut sift_abi::PgList, count: i32, keys: *mut u8);
request!(F2AsOrderMatches, matches: bool, scan: *mut u8);
request!(F2AsDrain, scan: *mut u8, emit: *mut u8);
request!(F2AsCompilePreds, scan: *mut u8, predicates: *mut sift_abi::PgList);
request!(F2AsScanSlab, relation: *mut sift_abi::HostRel, scan: *mut u8, store: *mut u8, schema: *mut u8, entry: *mut u8, head: u32, pending: *mut u8, snapshot: *mut sift_abi::HostSnap);
request!(F2AsScanSpan, relation: *mut sift_abi::HostRel, scan: *mut u8, schema: *mut u8, pin: *mut u8, predicates: *mut sift_abi::PgList, start: u32, end: u32, pending: *mut u8, snapshot: *mut sift_abi::HostSnap);
request!(F2AsOpenSlot, opened: bool, relation: *mut sift_abi::HostRel, scan: *mut u8, slot: *mut sift_abi::HostSlot, schema: *mut u8, entry: *mut u8, tail: *mut u8, manifest_version: u64, pin: *mut u8, snapshot: *mut sift_abi::HostSnap, context: *mut sift_abi::HostMemCtx);
request!(F2AsNoteParts, relation: *mut sift_abi::HostRel, parts: *mut c_void, count: i32, force: bool);
request!(F2AsInvalidate, relation: *mut sift_abi::HostRel);
request!(F2AsScanPreds, matched: bool, scan: *mut u8, batch: *mut u8, predicates: *mut sift_abi::PgList);
request!(F2AsValuesDatum, datum: u64, values: *mut u64, type_id: u32, length: i32, by_value: bool, context: *mut sift_abi::HostMemCtx, nulls: *mut bool);
request!(F2AsNumericException, datum: u64, view: *mut u8, row: i32);
request!(F2AsKeyNumeric, datum: u64, scale: i32, key: i64);
request!(F2AsNumericLeaf, fits: bool, scale: i32, datum: u64, key: i64);
request!(F2AsNumericBounds, fits: bool, scale: i32, datum: u64, lower: i64, upper: i64);
request!(F2AsBareDatum, datum: u64, type_id: u32, view: *mut u8, row: u32, context: *mut sift_abi::HostMemCtx);
request!(F2AsJsonbDatum, is_string: bool, view: *mut u8, row: i32, datum: u64);
request!(F2AsTextDatum, datum: u64, data: *mut u8, length: i32);
request!(F2AsDetoast, datum: u64, bytes: *mut u8, length: u32, size: u32);
request!(F2AsCopyDatum, copy: u64, datum: u64, by_value: bool, length: i32);
request!(F2AsFetchAttr, datum: u64, tuple: *mut u8, attribute: i32);
request!(F2AsScalarDatum, datum: u64, values: *mut u64, nulls: *mut bool, index: i32, descriptor: *mut sift_abi::PgTupleDesc, context: *mut sift_abi::HostMemCtx);
request!(F2AsArrayInfo, datum: u64, element_type: u32, count: i32, deconstruct: bool, type_id: u32, values: *mut u64, nulls: *mut bool, elements: i32);
request!(F2AsArrayMake, array: *mut u8, values: *mut u64, count: i32, element_type: u32, length: i32, by_value: bool, alignment: i32);
request!(F2AsKeyValue, type_id: u32, datum: u64, key: *mut u8);
request!(F2AsNumericDatum, datum: u64);
request!(F2AsTypeOid, result: u32, kind: i32, oid: u32, node: *mut sift_abi::PgNode);
request!(F2AsStrategy, strategy: i32, operator: u32, family: u32);
request!(F2AsOpProperties, operator: u32, family: u32, strategy: i32, left_type: u32, right_type: u32);
request!(F2AsFamilyMember, operator: u32, family: u32, left_type: u32, right_type: u32, strategy: i32);
request!(F2AsTypeCache, type_id: u32, family: u32, input_type: u32, equality: u32);
request!(F2AsTypeLayout, type_id: u32, by_value: bool, length: i32, alignment: i32);
request!(F2AsPrivateStrategy, strategy: i32, operator: u32, type_id: u32);
request!(F2AsComparable, valid: bool, text: bool, left: u32, right: u32);
request!(F2AsAttrType, relation: u32, number: i32, type_id: u32, typmod: i32, collation: u32);
request!(F2AsAttrNumber, number: i32, relation: u32, name: *mut core::ffi::c_char);
request!(F2AsCatalogName, result: *mut u8, kind: i32, oid: u32, number: i32, input: *mut u8);
request!(F2AsColType, column_type: u32, type_id: u32);
request!(F2AsNodeInfo, node: *mut sift_abi::PgNode, kind: i32, identifier: u32, metadata: u32, arguments: *mut u8, attribute: i32, type_id: u32, collation: u32, is_null: bool, datum: u64, cases: *mut c_void, default_result: *mut c_void, condition: *mut c_void, result: *mut u8);
request!(F2AsRelInfo, relation: *mut sift_abi::HostRel, indexes: *mut c_void, paths: *mut c_void, restrictions: *mut c_void, relid: u32, rows: f64);
request!(F2AsIndexInfo, index: *mut sift_abi::HostRel, oid: u32, access_method: u32, hypothetical: bool, no_predicate: bool, predicate_ok: bool, columns: i32, keys: *mut u8);
request!(F2AsPlannerKeys, root: *mut sift_abi::HostPlannerInfo, pathkeys: *mut c_void, limit: *mut u8, offset: *mut u8);
request!(F2AsPathKey, key: *mut u8, members: *mut c_void, collation: u32, family: u32, descending: bool, nulls_first: bool, expression: *mut sift_abi::PgNode);
request!(F2AsRestriction, clause: *mut c_void, restriction: *mut c_void);
request!(F2AsStringValue, value: *mut u8, node: *mut sift_abi::PgNode);
request!(F2AsLimits, query: *mut core::ffi::c_char, limit: *mut u8, offset: *mut u8);
request!(F2AsMakeVar, variable: *mut c_void, attribute: i32, type_id: u32, typmod: i32, collation: u32);
request!(F2AsNullTest, test: *mut c_void, argument: *mut c_void, is_null: bool);
request!(F2AsRelabel, result: *mut u8, argument: *mut c_void, type_id: u32, collation: u32);
request!(F2AsOpClause, clause: *mut c_void, operator: u32, left: *mut sift_abi::PgNode, right: *mut sift_abi::PgNode, collation: u32);
request!(F2AsBoolNot, result: *mut u8, expression: *mut sift_abi::PgNode);
request!(F2AsScalarArray, operator: u32, use_or: bool, collation: u32, left: *mut sift_abi::PgNode, right: *mut sift_abi::PgNode, expression: *mut sift_abi::PgNode);
request!(F2AsImplied, implied: bool, predicate: *mut sift_abi::PgNode, clauses: *mut c_void);
request!(F2AsImmutable, immutable: bool, expression: *mut sift_abi::PgNode);
request!(F2AsEstimate, result: *mut u8, root: *mut sift_abi::HostPlannerInfo, expression: *mut sift_abi::PgNode);
request!(F2AsVarattnos, expression: *mut sift_abi::PgNode, attributes: *mut u8);
request!(F2AsMutate, result: *mut u8, node: *mut sift_abi::PgNode, attribute: i32, type_id: u32, collation: u32, typmod: i32);
request!(F2AsInitExpr, state: *mut u8, expression: *mut sift_abi::PgNode);
request!(F2AsEvalExpr, datum: u64, use_context: bool, state: *mut u8, context: *mut sift_abi::HostMemCtx, is_null: bool);
request!(F2AsCreateContext, type_id: u32, context: *mut sift_abi::HostMemCtx, params: *mut u8);
request!(F2AsResetContext, free_context: bool, context: *mut sift_abi::HostMemCtx);
request!(F2AsShapeTest, column: *mut u8, type_id: u32, strategy: i32, datum: u64, alternatives: i32, predicates: *mut sift_abi::PgList, count: i32);
request!(F2AsZoneEmpty, view: *mut u8, index: i32, sample: u32, column: i32, empty: bool, predicates: *mut sift_abi::PgList, spec: *mut u8);
request!(F2AsCardView, view: *mut u8, relid: u32, required: bool);
request!(F2AsInitInput, input: *mut u8, relation: *mut sift_abi::HostRel);
request!(F2AsTimeBound, valid: bool, expression: *mut sift_abi::PgNode, spec: *mut u8, bound: *mut u8);
request!(F2AsEvalConst, valid: bool, spec: *mut u8, expression: *mut sift_abi::PgNode, datum: u64, is_null: bool);
request!(F2AsJsonMember, valid: bool, expression: *mut sift_abi::PgNode, text_output: bool, document: *mut c_void, key: *mut u8);
request!(F2AsMemberCol, spec: *mut u8, column: i32, attribute: i32, type_id: u32, jsonb_cast: bool, path: *mut u8);
request!(F2AsJsonKeys, spec: *mut u8, count: u32, keys: *mut u8, index: i32);
request!(F2AsColPreds, keys: *mut u8, valid: bool, spec: *mut u8, count: i32, predicates: *mut sift_abi::PgList, recheck: bool, lanes: i32);
request!(F2AsOrConsts, column: *mut u8, expression: *mut sift_abi::PgNode, type_id: u32, values: *mut u64, count: i32);
request!(F2AsParseScope, scope: *mut u8, input: *mut u8, error: *mut c_void);
request!(F2AsSchemaCreate, schema: *mut u8, relation: *mut sift_abi::HostRel, options: *mut u8, count: i32);
request!(F2AsPolicy, policy: *mut c_void, relation: *mut sift_abi::HostRel, schema: *mut u8, count: i32, keys: *mut u8, options: *mut u8);
request!(F2AsKll, options: *mut u8, columns: *mut u8, relation: *mut sift_abi::HostRel, settings: *mut c_void);
request!(F2AsSkipDecl, count: u32, declaration: *mut c_void);
request!(F2AsProjColumns, columns: *mut u8, store: *mut u8, spec: *mut u8);
request!(F2AsPartSpec, store: *mut u8, part: *mut u8, spec: *mut u8, columns: *mut u8);
request!(F2AsRowDead, dead: bool, scan: *mut u8, part: *mut u8, tid: u64);
request!(F2AsReadOpen, reader: *mut u8, store: *mut u8, part: *mut u8);
request!(F2AsCursorOpen, cursor: *mut u8, reader: *mut u8, spec: *mut u8);
request!(F2AsCursorNext, found: bool, cursor: *mut u8, rows: *mut c_void, count: i32);
request!(F2AsCursorSeek, found: bool, cursor: *mut u8, key: *mut u8, position: *mut c_void);
request!(F2AsCursorClose, cursor: *mut u8);
request!(F2AsSeekPrepare, count: i32, spec: *mut u8, relation: *mut sift_abi::HostRel, predicates: *mut sift_abi::PgList, length: i32, keys: *mut u8, result: *mut u8);
request!(F2AsProjChoose, choice: *mut c_void, context: *mut sift_abi::HostMemCtx, spec: *mut u8);
request!(F2AsServedGens, generations: *mut c_void, context: *mut sift_abi::HostMemCtx, choice: *mut c_void, count: i32);
request!(F2AsDerivedSpec, valid: bool, relation: *mut sift_abi::HostRel, base: *mut u8, spec: *mut u8, options: *mut u8);
request!(F2AsDerivedReady, relation: *mut sift_abi::HostRel, ready: bool, force: bool, ledger: *mut u8, strict: bool, base: *mut u8);
request!(F2AsNoteUnusable, relation: *mut sift_abi::HostRel, base: *mut u8, reason: *mut c_void);
request!(F2AsQuarantineGuard, allowed: bool, relation: *mut sift_abi::HostRel, callback: *mut u8, state: *mut u8, message: *mut core::ffi::c_char);
request!(F2AsDerivedBase, base: *mut u8, relation: *mut sift_abi::HostRel, spec: *mut u8, ledger: *mut u8, context: *mut sift_abi::HostMemCtx);
request!(F2AsHorizonGuard, release: bool, relation: *mut sift_abi::HostRel, guarded: bool);
request!(F2AsRefuseCandidate, context: *mut sift_abi::HostMemCtx, candidate: *mut c_void);
request!(F2AsQuarantinePlanned, relation: *mut sift_abi::HostRel);
request!(F2AsQuarantined, quarantined: bool, relation: *mut sift_abi::HostRel);
request!(F2AsExplain, name: *mut core::ffi::c_char, state: *mut u8, parts: i32);
request!(F2AsAdvice, relid: u32, rows: i64, reason: *mut c_void);
request!(F2AsPrune, verdict: i32, store: *mut u8, granule: u32, predicates: *mut sift_abi::PgList, context: *mut sift_abi::HostMemCtx);
request!(F2AsAnswered, answered: bool, store: *mut u8, granule: u32);
request!(F2AsRaiseError, code: i32, message: *mut core::ffi::c_char, hint: *mut core::ffi::c_char);
request!(F2AsCorrupt, relation: *mut sift_abi::HostRel, segment: u64, message: *mut core::ffi::c_char);
request!(F2AsInvariant, message: *mut core::ffi::c_char);
request!(F2AsFilterAction, accepted: bool, callback: *mut u8, context: *mut sift_abi::HostMemCtx, filter: *mut u8);
request!(F2AsInvoke, callback: *mut u8, context: *mut sift_abi::HostMemCtx);
request!(F2AsRecheck, accepted: bool, callback: sift_pg_agg_exec::abi::spec::HybridRecheck, context: *mut c_void, tid: u64);
request!(F2AsVet, accepted: bool, callback: *mut u8, context: *mut sift_abi::HostMemCtx, row: *mut c_void, tid: u64, recheck: bool);
request!(F2AsConsume, callback: *mut u8, context: *mut sift_abi::HostMemCtx, row: *mut c_void);
request!(F2AsSink, accepted: bool, callback: *mut u8, context: *mut sift_abi::HostMemCtx, part: *mut u8, last: bool, result: *mut u8);
request!(F2AsCompare, matched: bool, callback: *mut u8, context: *mut sift_abi::HostMemCtx, left: *mut sift_abi::PgNode, right: *mut sift_abi::PgNode);
request!(F2AsLookup, result: *mut u8, callback: *mut u8, context: *mut sift_abi::HostMemCtx, key: u64, index: u32);
request!(F2AsUnit, callback: *mut u8, scan: *mut u8, relation: *mut sift_abi::HostRel, entry: *mut u8, descriptor: *mut sift_abi::PgTupleDesc, pending: *mut u8, tail: *mut u8, manifest_version: u64, argument: *mut c_void);
request!(F2AsRow, callback: *mut u8, context: *mut sift_abi::HostMemCtx, tid: u64, row: *mut c_void);
pub(crate) unsafe fn read_slot_info(
    slot: *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AsSlotInfo) {
    let mut request = F2AsSlotInfo {
        slot,
        ..Default::default()
    };
    let status = unsafe { super::sift_f2as_slot_info(&mut request, err) };
    (status, request)
}
pub(crate) unsafe fn read_index_info(
    index: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AsIndexInfo) {
    let mut request = F2AsIndexInfo {
        index,
        ..Default::default()
    };
    let status = unsafe { super::sift_f2as_index_info(&mut request, err) };
    (status, request)
}
pub(crate) unsafe fn read_rel_info(
    relation: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AsRelInfo) {
    let mut request = F2AsRelInfo {
        relation,
        ..Default::default()
    };
    let status = unsafe { super::sift_f2as_rel_info(&mut request, err) };
    (status, request)
}
pub(crate) unsafe fn read_node_info(
    node: *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> (SiftStatus, F2AsNodeInfo) {
    let mut request = F2AsNodeInfo {
        node,
        ..Default::default()
    };
    let status = unsafe { super::sift_f2as_node_info(&mut request, err) };
    (status, request)
}
pub(crate) unsafe fn matches_entry_time(
    entry: *mut u8,
    window: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut request = F2AsEntryTime {
        entry,
        window,
        ..Default::default()
    };
    unsafe { super::sift_f2as_entry_time(&mut request, err) == SiftStatus::Ok && request.matches }
}
pub(crate) unsafe fn part_matches(
    part: *mut u8,
    keys: *mut u8,
    window: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut overlap = F2AsPartOverlap {
            part,
            keys,
            ..Default::default()
        };
        if super::sift_f2as_part_overlap(&mut overlap, err) != SiftStatus::Ok || !overlap.overlaps {
            return false;
        }
        let mut request = F2AsPartTime {
            part,
            window,
            ..Default::default()
        };
        super::sift_f2as_part_time(&mut request, err) == SiftStatus::Ok && request.matches
    }
}
