/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "postgres/pg_storage.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/planning.h"
#include "agg/star/ffi.h"
#include "agg/ffi.h"
#include "agg/vec.h"
#include "col/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/skip/skip.h"
#include "core/compat.h"
#include "core/f2/ffi.h"
#include "core/ffi.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"

/*
 * host_pg/f2_agg_pg_expr.c - PostgreSQL API leaves
 * for `r3_f2as_ffi` (AST, Expr, Tuplesort, Slot, Qual, Datum, StoreSchema, ProjAM).
 */
/* check-memory: allow-allocs follows statement quals/preds/dims */
#include "postgres/pg_storage.h"
#include "postgres/requests.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "storage/predicate.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/planning.h"
#include "agg/star/ffi.h"
#include "agg/ffi.h"
#include "agg/vec.h"
#include "col/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/skip/skip.h"
#include "core/compat.h"
#include "core/f2/ffi.h"
#include "core/ffi.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/store/ops.h"
#include "postgres/callbacks/ast.h"

static inline const char *
sift_vstr_bytes(const SiftStrView *v)
{
	return v->len <= 12 ? (const char *) v + 4 : v->u.ptr;
}

static inline bool
sift_int_pair(Oid coltype, Oid argtype)
{
	return (coltype == INT2OID || coltype == INT4OID || coltype == INT8OID) && (argtype == INT2OID || argtype == INT4OID || argtype == INT8OID);
}

static inline bool
sift_proj_sort_row_dead(const SiftPendDelIndex *dv_dead, const SiftPendDelIndex *pend, uint64 tid)
{
	return (dv_dead != NULL && sift_pdel_idx_has(dv_dead, tid)) || (pend != NULL && sift_pdel_idx_has(pend, tid));
}

static inline void
sift_f2_scan_emit_tid(IndexScanDesc scan, F2Scan *s, uint64 t)
{
	sift_f2_tid_set(&scan->xs_heaptid, t >> 1);
	scan->xs_recheck = (t & 1) != 0;
	if (scan->xs_want_itup)
		scan->xs_hitup = sift_f2_returned_tuple(scan, s);
}




typedef struct F2AsDpredCtx
{
	AttrNumber	attno;
	Oid			vartype, collid;
	int32		typmod;
} F2AsDpredCtx;

#define sift_r3_rs_sort_part_next ((SiftStatus (*)(void *arg, uint64 *tid, const SiftCell **row, bool *r, SiftErrBuf *err)) sift_vtbl_f2_agg_host[63])
extern void sift_r3_rs_cb_dispatch(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
#define sift_f2_agg_text_view ((SiftStrView (*)(const ColView *cv, int r, bool copy)) sift_vtbl_f2_agg_host[33])
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);
extern bool sift_text_bytes_equal(Oid collid);

static bool
f2as_sort_part_next_cb(void *a, uint64 *t, const SiftCell **row)
{
	bool		r = false;
	SIFT_RS_CALL(NULL, sift_r3_rs_sort_part_next(a, t, row, &r, &_sift_eb));
	return r;
}
static void f2as_rest_sink_cb(void *a, const SiftF2Batch *b) { sift_r3_rs_cb_dispatch(0, a, (void *) (uintptr_t) b, NULL, NULL, 0); }
static void f2as_proj_pick_cb(void *a) { sift_r3_rs_cb_dispatch(7, a, NULL, NULL, NULL, 0); }
static void f2as_proj_src_cb(void *a) { sift_r3_rs_cb_dispatch(8, a, NULL, NULL, NULL, 0); }

static Node *
f2as_dpred_mut(Node *n, void *c)
{
	const F2AsDpredCtx *ctx = c;
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varattno == ctx->attno && ((const Var *) n)->varlevelsup == 0)
	{
		Param	   *p = makeNode(Param);
		p->paramkind = PARAM_EXTERN;
		p->paramid = 1;
		p->paramtype = ctx->vartype;
		p->paramtypmod = ctx->typmod;
		p->paramcollid = ctx->collid;
		p->location = ((const Var *) n)->location;
		return (Node *) p;
	}
	return expression_tree_mutator(n, f2as_dpred_mut, c);
}

static void
f2as_limits(const Query *query, void **limit, void **offset)
{
	*limit = query->limitCount;
	*offset = query->limitOffset;
}


#define F2AS_READ(name, request, ...) \
	SiftStatus name(request *r, SiftErrBuf *err) \
	{ __VA_ARGS__ return SIFT_STATUS_OK; }

#define F2AS_CALL(name, request, ...) \
	SiftStatus name(request *r, SiftErrBuf *err) \
	{ \
	    SiftStatus st; \
	    SIFT_HOST_TRY(err, st) { __VA_ARGS__ } \
	    SIFT_HOST_CATCH(); \
	    return st; \
	}

F2AS_CALL(sift_f2as_tuple_desc, F2AsTupleDesc, r->descriptor = CreateTemplateTupleDesc(r->columns);)
F2AS_CALL(sift_f2as_tuple_entry, F2AsTupleEntry, TupleDescInitEntry(r->descriptor, (AttrNumber) r->attribute, r->name, r->type_id, r->typmod, r->dimensions);)
F2AS_CALL(sift_f2as_tuple_finalize, F2AsTupleFinalize, sift_tupdesc_finalize(r->descriptor);)
F2AS_CALL(sift_f2as_slot_create, F2AsSlotCreate, r->slot = MakeSingleTupleTableSlot(r->descriptor, r->minimal ? &TTSOpsMinimalTuple : &TTSOpsVirtual);)
F2AS_CALL(sift_f2as_slot_drop, F2AsSlotDrop, ExecDropSingleTupleTableSlot(r->slot);)
F2AS_CALL(sift_f2as_slot_action, F2AsSlotAction, (r->action == 0   ? ExecClearTuple(r->slot)
								  : r->action == 1 ? (void) ExecStoreVirtualTuple(r->slot)
								  : r->action == 2 ? (void) ExecStoreMinimalTuple(r->source, r->slot, false)
								  : r->action == 3 ? (void) ExecCopySlot(r->slot, r->source)
												   : slot_getallattrs(r->slot));)
F2AS_CALL(sift_f2as_slot_copy, F2AsSlotCopy, r->tuple = ExecCopySlotMinimalTuple(r->slot);)
F2AS_CALL(sift_f2as_slot_attr, F2AsSlotAttr, r->datum = (uint64) slot_getattr(r->slot, (AttrNumber) r->attribute, &r->is_null);)
F2AS_CALL(sift_f2as_tuple_form, F2AsTupleForm, r->tuple = r->is_index ? (void *) index_form_tuple(r->descriptor, r->values, r->nulls) : (void *) heap_form_tuple(r->descriptor, r->values, r->nulls);)
F2AS_CALL(sift_f2as_tuple_free, F2AsTupleFree, heap_freetuple(r->tuple);)
F2AS_READ(sift_f2as_slot_info, F2AsSlotInfo,
	TupleTableSlot *s = r->slot;
	r->descriptor = s->tts_tupleDescriptor;
	r->values = s->tts_values;
	r->nulls = s->tts_isnull;
	r->columns = s->tts_tupleDescriptor->natts;
)
F2AS_READ(sift_f2as_attr_info, F2AsAttrInfo,
	Form_pg_attribute a = TupleDescAttr((TupleDesc) r->descriptor, r->index);
	r->type_id = a->atttypid;
	r->typmod = a->atttypmod;
	r->dimensions = a->attndims;
	r->length = a->attlen;
	r->by_value = a->attbyval;
	r->dropped = a->attisdropped;
	r->name = NameStr(a->attname);
	r->attribute = a;
	r->columns = ((TupleDesc) r->descriptor)->natts;
)

F2AS_CALL(sift_f2as_sort_begin, F2AsSortBegin, r->sort = tuplesort_begin_heap(r->descriptor, r->keys, r->attributes, r->operators, r->collations, r->nulls_first, r->work_mem, NULL, TUPLESORT_RANDOMACCESS);)
F2AS_CALL(sift_f2as_sort_put, F2AsSortPut, tuplesort_puttupleslot(r->sort, r->slot);)
F2AS_CALL(sift_f2as_sort_get, F2AsSortGet, r->found = tuplesort_gettupleslot(r->sort, r->forward, false, r->slot, NULL);)
F2AS_CALL(sift_f2as_sort_action, F2AsSortAction, (r->action == 0   ? tuplesort_performsort
								  : r->action == 1 ? tuplesort_rescan
								  : r->action == 2 ? tuplesort_markpos
								  : r->action == 3 ? tuplesort_restorepos
												   : tuplesort_end)(r->sort);)

F2AS_CALL(sift_f2as_index_scan, F2AsIndexScan,
	IndexScanDesc sc = RelationGetIndexScan(r->index, r->keys, r->order_by);
	sift_quarantine_net(r->index, sift_meta_peek_format(r->index).flags);
	SIFT_COL_OPEN_GATE();
	r->scan = sc;
)
F2AS_CALL(sift_f2as_ioss_take, F2AsIossTake, r->taken = sift_col_ioss_take(r->scan, &r->visible, &r->covered, r->data);)
F2AS_CALL(sift_f2as_snapshot, F2AsSnapshot,
	Snapshot	sn = r->snapshot;
	r->mvcc = sn && IsMVCCSnapshot(sn);
	r->snapshot_cid = sn ? sn->curcid : 0;
	r->current_cid = GetCurrentCommandId(false);
	r->serializable = IsolationIsSerializable();
	r->has_active = ActiveSnapshotSet();
	r->active = r->has_active ? GetActiveSnapshot() : GetTransactionSnapshot();
	r->conflict = r->active && r->relation && r->serializable && CheckForSerializableConflictOutNeeded(r->relation, r->snapshot);
)
SiftStatus sift_f2as_interrupts(SiftErrBuf *err) { SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS()); }
F2AS_CALL(sift_f2as_visibility, F2AsVisibility, r->status = visibilitymap_get_status(r->relation, r->block, r->buffer);)
F2AS_READ(sift_f2as_stat_add, F2AsStatAdd, sift_stat_add((SiftStat) r->statistic, r->amount);)
F2AS_READ(sift_f2as_scan_stat, F2AsScanStat,
	if (r->statistic == 0)
		F2_STAT_ADD(zone_skipped, r->amount);
	else if (r->statistic == 1)
		F2_STAT_ADD(strides_pruned, r->amount);
	else if (r->statistic == 2)
		F2_STAT(partitions_time_skipped);
	else if (r->statistic == 3)
		F2_STAT_ADD(parts_time_skipped, r->amount);
	else if (r->statistic == 4)
		F2_STAT_ADD(prefetched, r->amount);
	else if (r->statistic == 5)
		sift_stat_add(SIFT_STAT_ROWS_DIRTY, (int64) r->amount);
)
SiftStatus sift_f2as_scan_gate(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_F2_GATE(SIFT_F2_GATE_PROJ_SCAN_REST)); }
F2AS_READ(sift_f2as_costs, F2AsCosts,
	r->sequential_page = seq_page_cost;
	r->random_page = random_page_cost;
	r->cpu_tuple = cpu_tuple_cost;
	r->cpu_operator = cpu_operator_cost;
	r->work_mem = (uint64) work_mem;
	r->budget = (uint64) sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM);
	r->max_scale = sift_limit(int_digits, SIFT_COL_MAX_SCALE);
	r->max_keys = sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX);
	r->next_part = (void *) f2as_sort_part_next_cb;
	r->rest_sink = (void *) f2as_rest_sink_cb;
	r->pick_projection = (void *) f2as_proj_pick_cb;
	r->projection_source = (void *) f2as_proj_src_cb;
	r->path_methods = (void *) &sift_agg_proj_sort_path_methods;
)
F2AS_READ(sift_f2as_index_cost, F2AsIndexCost, r->cpu_index_tuple = cpu_index_tuple_cost;)

F2AS_CALL(sift_f2as_scan_count, F2AsScanCount, sift_f2_scan_count(r->scan);)
F2AS_CALL(sift_f2as_scan_collect, F2AsScanCollect, sift_f2_scan_collect(r->scan, r->batch);)
F2AS_CALL(sift_f2as_emit_tid, F2AsEmitTid, sift_f2_scan_emit_tid(r->scan, r->batch, r->tid);)
F2AS_CALL(sift_f2as_scan_append, F2AsScanAppend, r->result = sift_f2_scan_append_ext(r->scan, r->count);)
F2AS_CALL(sift_f2as_scan_plan, F2AsScanPlan, r->plan = (void *) sift_f2_scan_plan_get(r->scan, r->key);)
F2AS_READ(sift_f2as_scan_bound, F2AsScanBound, r->index = r->first ? sift_f2_first_reaching(r->scan, r->bound) : sift_f2_last_overlapping(r->scan, r->count, r->bound);)
F2AS_READ(sift_f2as_select_entry, F2AsSelectEntry, r->selected = sift_f2_select_entry(r->entry, r->view, r->keys, r->time, r->window);)
F2AS_READ(sift_f2as_entry_time, F2AsEntryTime, r->matches = sift_f2_entry_meets_time(r->entry, r->window);)
F2AS_READ(sift_f2as_part_time, F2AsPartTime, r->matches = sift_f2_part_meets_time(r->part, r->window);)
F2AS_READ(sift_f2as_part_overlap, F2AsPartOverlap, r->overlaps = sift_f2_part_overlaps(r->part, r->keys);)
F2AS_CALL(sift_f2as_part_wanted, F2AsPartWanted, r->wanted = sift_f2_part_wanted(r->part, r->keys, r->window);)
F2AS_CALL(sift_f2as_slab_wanted, F2AsSlabWanted, r->wanted = sift_f2_slab_wanted(r->slab, r->keys, r->window, r->spec);)
F2AS_READ(sift_f2as_bounds_wanted, F2AsBoundsWanted, r->wanted = sift_f2_l0_bounds_wanted(r->bounds, r->keys, r->window, sift_f2_spec_key_sig(r->spec));)
F2AS_CALL(sift_f2as_key_set, F2AsKeySet, r->valid = sift_f2_key_set(r->relation, r->spec, r->predicates, r->count, r->keys);)
F2AS_CALL(sift_f2as_key_union, F2AsKeyUnion, sift_f2_key_set_union(r->dest, r->left, r->right, r->spec);)
F2AS_CALL(sift_f2as_time_window, F2AsTimeWindow, r->valid = sift_f2_time_window(r->spec, r->predicates, r->count, r->window);)
F2AS_CALL(sift_f2as_key_plan, F2AsKeyPlan, sift_f2_key_plan(r->relation, r->spec, r->predicates, r->count, r->keys, r->plan);)
F2AS_CALL(sift_f2as_rel_key_spec, F2AsRelKeySpec, r->valid = sift_f2_rel_key_spec(r->relation, r->spec);)
F2AS_CALL(sift_f2as_row_bound, F2AsRowBound, sift_key_plan_row_bound(r->key, r->plan, (SiftKeyOp) r->operator, r->value, r->count);)
F2AS_CALL(sift_f2as_build_keys, F2AsBuildKeys, sift_key_plan_build(r->plan, r->predicates, r->count, r->keys);)
F2AS_CALL(sift_f2as_order_matches, F2AsOrderMatches, r->matches = sift_f2_native_order_matches(r->scan);)
F2AS_CALL(sift_f2as_drain, F2AsDrain, sift_f2_stream_drain(r->scan, (void (*) (F2Scan *, uint64)) r->emit);)
F2AS_CALL(sift_f2as_compile_preds, F2AsCompilePreds, compile_preds(r->scan, r->predicates);)
F2AS_CALL(sift_f2as_scan_slab, F2AsScanSlab, scan_slab(r->relation, r->scan, r->store, r->schema, r->entry, r->head, r->pending, r->snapshot);)
F2AS_CALL(sift_f2as_scan_span, F2AsScanSpan, scan_span(r->relation, r->scan, r->schema, r->pin, r->predicates, r->start, r->end, r->pending, r->snapshot);)
F2AS_CALL(sift_f2as_open_slot, F2AsOpenSlot, r->opened = part_open_slot(r->relation, r->scan, r->slot, r->schema, r->entry, r->tail, r->manifest_version, r->pin, r->snapshot, PG_UINT32_MAX, r->context);)
F2AS_CALL(sift_f2as_note_parts, F2AsNoteParts, sift_f2_maint_note_parts(r->relation, r->parts, r->count, r->force);)
#ifdef SIFT_TESTING
F2AS_CALL(sift_f2as_invalidate, F2AsInvalidate, sift_col_test_inval(r->relation);)
#else
F2AS_READ(sift_f2as_invalidate, F2AsInvalidate, (void) r;)
#endif
F2AS_CALL(sift_f2as_scan_preds, F2AsScanPreds, r->matched = scan_preds(r->scan, r->batch, r->predicates);)

F2AS_CALL(sift_f2as_values_datum, F2AsValuesDatum, r->datum = (uint64) sift_col_values_datum(r->values, r->type_id, (int16) r->length, r->by_value, r->context, r->nulls);)
F2AS_CALL(sift_f2as_numeric_exception, F2AsNumericException, r->datum = (uint64) sift_f2_view_numeric_exception(r->view, r->row);)
F2AS_CALL(sift_f2as_key_numeric, F2AsKeyNumeric, r->datum = (uint64) sift_col_key_numeric(r->scale, r->key);)
F2AS_CALL(sift_f2as_numeric_leaf, F2AsNumericLeaf, r->fits = sift_col_numeric_leaf_key(r->scale, (Datum) r->datum, &r->key);)
F2AS_CALL(sift_f2as_numeric_bounds, F2AsNumericBounds,
	r->fits = sift_col_numeric_key_fits(r->scale, (Datum) r->datum);
	if (r->fits)
	{
		r->lower = sift_col_numeric_key(r->scale, (Datum) r->datum, SIFT_COL_ROUND_DOWN);
		r->upper = sift_col_numeric_key(r->scale, (Datum) r->datum, SIFT_COL_ROUND_UP);
	}
)
F2AS_CALL(sift_f2as_bare_datum, F2AsBareDatum, r->datum = (uint64) sift_f2_bare_datum_of(r->type_id, r->view, r->row, r->context);)
F2AS_CALL(sift_f2as_jsonb_datum, F2AsJsonbDatum,
	JsonbValue	v = {.type = jbvNull};
	if (r->is_string)
	{
		SiftStrView sv = sift_f2_agg_text_view(r->view, r->row, false);
		v = (JsonbValue) {.type = jbvString, .val.string = {.len = sv.len, .val = (char *) sift_vstr_bytes(&sv)}};
	}
	r->datum = (uint64) JsonbPGetDatum(JsonbValueToJsonb(&v));
)
F2AS_CALL(sift_f2as_text_datum, F2AsTextDatum, r->datum = (uint64) PointerGetDatum(cstring_to_text_with_len(r->data, r->length));)
F2AS_CALL(sift_f2as_detoast, F2AsDetoast,
	struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) r->datum));
	r->bytes = VARDATA_ANY(t);
	r->length = (uint32) VARSIZE_ANY_EXHDR(t);
	r->size = (uint32) VARSIZE_ANY(t);
)
F2AS_CALL(sift_f2as_copy_datum, F2AsCopyDatum, r->copy = (uint64) datumCopy((Datum) r->datum, r->by_value, (int16) r->length);)
F2AS_READ(sift_f2as_fetch_attr, F2AsFetchAttr, r->datum = (uint64) fetch_att(r->tuple, true, r->attribute);)
F2AS_CALL(sift_f2as_scalar_datum, F2AsScalarDatum, r->datum = (uint64) sift_derived_scalar_datum(r->values, r->nulls, r->index, *(const SiftCell *) r->descriptor, r->context);)
F2AS_CALL(sift_f2as_array_info, F2AsArrayInfo,
	ArrayType  *a = DatumGetArrayTypeP((Datum) r->datum);
	r->element_type = ARR_ELEMTYPE(a);
	r->count = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
	if (r->deconstruct)
		sift_store_deconstruct_array(a, r->type_id, r->values, r->nulls, &r->elements);
)
F2AS_CALL(sift_f2as_array_make, F2AsArrayMake, r->array = construct_array(r->values, r->count, r->element_type, (int) r->length, r->by_value, (char) r->alignment);)
F2AS_CALL(sift_f2as_key_value, F2AsKeyValue, key_value(r->type_id, -1, (Datum) r->datum, r->key);)
F2AS_CALL(sift_f2as_numeric_datum, F2AsNumericDatum, r->datum = (uint64) NumericGetDatum(DatumGetNumeric((Datum) r->datum));)

F2AS_CALL(sift_f2as_type_oid, F2AsTypeOid, r->result = r->kind == 0   ? getBaseType(r->oid)
										  : r->kind == 1 ? exprType(r->node)
										  : r->kind == 2 ? get_commutator(r->oid)
										  : r->kind == 3 ? get_negator(r->oid)
										  : r->kind == 4 ? get_opcode(r->oid)
										  : r->kind == 5 ? get_opclass_family(r->oid)
										  : r->kind == 6 ? get_opclass_input_type(r->oid)
										  : r->kind == 7 ? GetDefaultOpClass(r->oid, BTREE_AM_OID)
										  : r->kind == 8 ? sift_default_btree_opclass(r->oid)
										  : r->kind == 9 ? sift_default_btree_opfamily(r->oid)
														   : get_array_type(r->oid);)
F2AS_CALL(sift_f2as_strategy, F2AsStrategy, r->strategy = get_op_opfamily_strategy(r->operator, r->family);)
F2AS_CALL(sift_f2as_op_properties, F2AsOpProperties, get_op_opfamily_properties(r->operator, r->family, false, &r->strategy, &r->left_type, &r->right_type);)
F2AS_CALL(sift_f2as_family_member, F2AsFamilyMember, r->operator = get_opfamily_member(r->family, r->left_type, r->right_type, (int16) r->strategy);)
F2AS_CALL(sift_f2as_type_cache, F2AsTypeCache,
	TypeCacheEntry *t = lookup_type_cache(r->type_id, TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR);
	r->family = t->btree_opf;
	r->input_type = t->btree_opintype;
	r->equality = t->eq_opr;
)
F2AS_CALL(sift_f2as_type_layout, F2AsTypeLayout,
	int16		el;
	char		ea;
	get_typlenbyvalalign(r->type_id, &el, &r->by_value, &ea);
	r->length = el;
	r->alignment = (int32) ea;
)
F2AS_CALL(sift_f2as_private_strategy, F2AsPrivateStrategy, r->strategy = sift_agg_qual_private_strategy(r->operator, r->type_id);)
F2AS_CALL(sift_f2as_comparable, F2AsComparable, r->valid = r->text ? sift_text_bytes_equal(r->left) : sift_int_pair(r->left, r->right);)
F2AS_CALL(sift_f2as_attr_type, F2AsAttrType, get_atttypetypmodcoll(r->relation, (AttrNumber) r->number, &r->type_id, &r->typmod, &r->collation);)
F2AS_CALL(sift_f2as_attr_number, F2AsAttrNumber, r->number = get_attnum(r->relation, r->name);)
F2AS_CALL(sift_f2as_catalog_name, F2AsCatalogName,
		  r->result = r->kind == 0	 ? (void *) get_rel_name(r->oid)
					: r->kind == 1 ? (void *) get_attname(r->oid, (AttrNumber) r->number, false)
					: r->kind == 2 ? (void *) quote_identifier(r->input)
					: r->kind == 3
						? (void *) quote_qualified_identifier(get_namespace_name(get_rel_namespace(r->oid)),
															  get_rel_name(r->oid))
						: (void *) quote_literal_cstr(r->input);)
F2AS_CALL(sift_f2as_col_type, F2AsColType, r->column_type = (uint32) sift_col_type_of_oid(r->type_id);)

F2AS_READ(sift_f2as_node_info, F2AsNodeInfo, const Node *n = r->node; if (n != NULL) {
		r->kind = IsA(n, OpExpr)				? 1
					: IsA(n, FuncExpr)			? 2
					: IsA(n, Var)				? 3
					: IsA(n, Const)				? 4
					: is_orclause(n)			? 5
					: is_andclause(n)			? 6
					: IsA(n, NullTest)			? 7
					: IsA(n, ScalarArrayOpExpr) ? 8
					: IsA(n, CaseExpr)			? 9
					: IsA(n, CoerceViaIO)		? 10
					: IsA(n, CustomPath)		? 11
												: 0;
		if (r->kind == 1)
			(r->identifier = ((const OpExpr *) n)->opno, r->metadata = ((const OpExpr *) n)->inputcollid, r->arguments = ((const OpExpr *) n)->args);
		else if (r->kind == 2)
			(r->identifier = ((const FuncExpr *) n)->funcid, r->metadata = ((const FuncExpr *) n)->funcresulttype, r->arguments = ((const FuncExpr *) n)->args);
		else if (r->kind == 3)
		{
			const Var  *v = (const Var *) n;
			r->identifier = v->varno;
			r->attribute = v->varattno;
			r->metadata = v->varlevelsup;
			r->type_id = v->vartype;
			r->collation = v->varcollid;
		}
		else if (r->kind == 4)
			(r->identifier = ((const Const *) n)->consttype, r->is_null = ((const Const *) n)->constisnull, r->datum = (uint64) ((const Const *) n)->constvalue);
		else if (r->kind == 5 || r->kind == 6)
			r->arguments = ((const BoolExpr *) n)->args;
		else if (r->kind == 7)
			(r->arguments = ((const NullTest *) n)->arg, r->is_null = ((const NullTest *) n)->nulltesttype == IS_NULL);
		else if (r->kind == 8)
			(r->identifier = ((const ScalarArrayOpExpr *) n)->opno, r->metadata = ((const ScalarArrayOpExpr *) n)->inputcollid, r->arguments = ((const ScalarArrayOpExpr *) n)->args);
		else if (r->kind == 9)
		{
			const CaseExpr *ce = (const CaseExpr *) n;
			r->arguments = ce->arg;
			r->cases = ce->args;
			r->default_result = ce->defresult;
			if (list_length(ce->args) == 1)
			{
				const CaseWhen *cw = linitial_node(CaseWhen, ce->args);
				r->condition = cw->expr;
				r->result = cw->result;
			}
		}
		else if (r->kind == 10)
			(r->identifier = ((const CoerceViaIO *) n)->resulttype, r->arguments = ((const CoerceViaIO *) n)->arg);
		else if (r->kind == 11)
			r->arguments = (void *) ((const CustomPath *) n)->methods;
	})
F2AS_READ(sift_f2as_rel_info, F2AsRelInfo,
	const RelOptInfo *rel = r->relation;
	r->indexes = rel->indexlist;
	r->paths = rel->pathlist;
	r->restrictions = rel->baserestrictinfo;
	r->relid = rel->relid;
	r->rows = rel->rows;
)
F2AS_READ(sift_f2as_index_info, F2AsIndexInfo,
	const IndexOptInfo *ix = r->index;

	r->oid = ix->indexoid;
	r->access_method = ix->relam;
	r->hypothetical = ix->hypothetical;
	r->no_predicate = ix->indpred == NIL;
	r->predicate_ok = r->no_predicate || ix->predOK;
	r->columns = ix->ncolumns;
	r->keys = ix->indexkeys;)
F2AS_READ(sift_f2as_planner_keys, F2AsPlannerKeys,
	const PlannerInfo *rt = r->root;
	r->pathkeys = rt->query_pathkeys;
	f2as_limits(rt->parse, &r->limit, &r->offset);
)
F2AS_READ(sift_f2as_path_key, F2AsPathKey,
	const PathKey *pk = r->key;
	r->members = pk->pk_eclass->ec_members;
	r->collation = pk->pk_eclass->ec_collation;
	r->family = pk->pk_opfamily;
	r->descending = sift_pathkey_descending(pk);
	r->nulls_first = pk->pk_nulls_first;
	r->expression = list_length(pk->pk_eclass->ec_members) > 0 ? ((const EquivalenceMember *) linitial(pk->pk_eclass->ec_members))->em_expr : NULL;
)
F2AS_READ(sift_f2as_restriction, F2AsRestriction, r->clause = ((const RestrictInfo *) r->restriction)->clause;)
F2AS_READ(sift_f2as_string_value, F2AsStringValue, r->value = (void *) strVal(r->node);)
F2AS_READ(sift_f2as_limits, F2AsLimits, f2as_limits(r->query, &r->limit, &r->offset);)

F2AS_CALL(sift_f2as_make_var, F2AsMakeVar, r->variable = makeVar(1, (AttrNumber) r->attribute, r->type_id, r->typmod, r->collation, 0);)
F2AS_CALL(sift_f2as_null_test, F2AsNullTest, r->test = makeNode(NullTest), ((NullTest *) r->test)->arg = r->argument, ((NullTest *) r->test)->nulltesttype = r->is_null ? IS_NULL : IS_NOT_NULL, ((NullTest *) r->test)->location = -1;)
F2AS_CALL(sift_f2as_relabel, F2AsRelabel, r->result = makeRelabelType(r->argument, r->type_id, -1, r->collation, COERCE_IMPLICIT_CAST);)
Const *
sift_f2as_make_const(Oid typ, Oid coll, int len, uint64 value, bool byval, SiftErrBuf *err)
{
	F2AGG_TRY_RET(err, Const *, NULL, makeConst(typ, -1, coll, len, (Datum) value, false, byval));
}

F2AS_CALL(sift_f2as_op_clause, F2AsOpClause, r->clause = make_opclause(r->operator, BOOLOID, false, r->left, r->right, InvalidOid, r->collation);)
F2AS_CALL(sift_f2as_bool_not, F2AsBoolNot, r->result = makeBoolExpr(NOT_EXPR, list_make1(r->expression), -1);)
F2AS_CALL(sift_f2as_scalar_array, F2AsScalarArray,
	ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
	*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = r->operator, .opfuncid = get_opcode(r->operator), .useOr = r->use_or, .inputcollid = r->collation, .args = list_make2(r->left, r->right), .location = -1};
	r->expression = sa;
)
F2AS_CALL(sift_f2as_implied, F2AsImplied, r->implied = predicate_implied_by(list_make1(r->predicate), r->clauses, false);)
F2AS_CALL(sift_f2as_immutable, F2AsImmutable, r->immutable = !contain_var_clause(r->expression) && !contain_volatile_functions(r->expression) && !contain_subplans(r->expression);)
F2AS_CALL(sift_f2as_estimate, F2AsEstimate, r->result = estimate_expression_value(r->root, r->expression);)
F2AS_CALL(sift_f2as_varattnos, F2AsVarattnos, pull_varattnos(r->expression, 1, r->attributes);)
F2AS_CALL(sift_f2as_mutate, F2AsMutate, r->result = f2as_dpred_mut(r->node, &(F2AsDpredCtx) {(AttrNumber) r->attribute, r->type_id, r->collation, r->typmod});)
F2AS_CALL(sift_f2as_init_expr, F2AsInitExpr, r->state = ExecInitExpr(r->expression, NULL);)
F2AS_CALL(sift_f2as_eval_expr, F2AsEvalExpr, r->datum = (uint64) (r->use_context ? ExecEvalExprSwitchContext(r->state, r->context, &r->is_null) : ExecEvalExpr(r->state, r->context, &r->is_null));)
F2AS_CALL(sift_f2as_create_context, F2AsCreateContext,
	ExprContext *ec = CreateStandaloneExprContext();
	ParamListInfo pli = makeParamList(1);
	pli->params[0] = (ParamExternData) {.value = (Datum) 0, .isnull = true, .pflags = PARAM_FLAG_CONST, .ptype = r->type_id};
	ec->ecxt_param_list_info = pli;
	r->context = ec;
	r->params = pli;
)
F2AS_CALL(sift_f2as_reset_context, F2AsResetContext, (r->free_context ? FreeExprContext((ExprContext *) r->context, true) : ResetExprContext((ExprContext *) r->context));)
void
sift_f2as_set_param(ParamListInfo pli, uint64 value)
{
	pli->params[0].isnull = false;
	pli->params[0].value = (Datum) value;
}

F2AS_CALL(sift_f2as_shape_test, F2AsShapeTest,
	SiftColWTest t;
	const SiftColPred *alt[2];
	int			n[2];
	sift_col_shape_test(r->column, r->type_id, r->strategy, (Datum) r->datum, CurrentMemoryContext, &t);
	r->alternatives = sift_colw_alts(&t, alt, n);
	r->predicates = (void *) alt[0];
	r->count = n[0];
)
F2AS_CALL(sift_f2as_zone_empty, F2AsZoneEmpty,
	SiftCardZone z = sift_card_zone(r->view, r->index, r->sample), h = sift_card_zone(r->view, r->column, r->sample);
	SiftZone	zn = {.min = z.min, .max = z.max, .nnull = z.nnull};
	r->empty = z.nnull <= h.nnull && sift_f2_zone_verdict(r->predicates, r->spec, &zn, ((const SiftCardStatsView *) r->view)->sample[r->sample].nrows, false, NULL) == Z_NONE;
)
F2AS_CALL(sift_f2as_card_view, F2AsCardView, r->view = (void *) sift_f2_agg_card_view(r->relid, r->required);)
F2AS_CALL(sift_f2as_init_input, F2AsInitInput, sift_agg_input_init_rel(r->input, r->relation);)
F2AS_CALL(sift_f2as_time_bound, F2AsTimeBound, r->valid = sift_agg_time_bound_of(r->expression, SIFT_AGG_BQ_RELID, r->spec, r->bound);)
F2AS_CALL(sift_f2as_eval_const, F2AsEvalConst, r->valid = sift_f2_agg_eval_const_or_runtime(r->spec, r->expression, (Datum *) &r->datum, &r->is_null);)
F2AS_CALL(sift_f2as_json_member, F2AsJsonMember, r->valid = sift_agg_json_member(r->expression, r->text_output, (const Var **) &r->document, (const char **) &r->key);)
F2AS_CALL(sift_f2as_member_col, F2AsMemberCol,
	SiftAggCol	col = sift_agg_member_col(r->spec, (AttrNumber) r->column);
	r->attribute = col.attno;
	r->type_id = col.typid;
	r->jsonb_cast = col.jsonb_cast;
	r->path = sift_agg_member_path(r->spec, col.jmember);
)
F2AS_CALL(sift_f2as_json_keys, F2AsJsonKeys, sift_agg_json_append_scankeys(r->spec, r->count, true, r->keys, &r->index);)
F2AS_CALL(sift_f2as_col_preds, F2AsColPreds,
	ColKeys    *ck = r->keys;
	r->valid = sift_col_key_preds(r->spec, r->count, ck, r->predicates);
	r->recheck = ck->recheck;
	r->lanes = r->valid ? sift_f2_net_lane_preds(ck->defs, r->predicates, sift_col_preds_keep(r->predicates, r->count)) : 0;
)
F2AS_CALL(sift_f2as_or_consts, F2AsOrConsts, r->column = (void *) sift_col_or_consts(r->expression, &r->type_id, (Datum **) &r->values, &r->count);)

F2AS_CALL(sift_f2as_parse_scope, F2AsParseScope, r->scope = sift_scope_parse(r->input, (const char **) &r->error);)
F2AS_CALL(sift_f2as_schema_create, F2AsSchemaCreate, r->schema = sift_cschema_create(r->relation, r->options, r->count);)
F2AS_CALL(sift_f2as_policy, F2AsPolicy, r->policy = (void *) sift_cc_policy_for_columns(r->relation, r->schema, r->count, r->keys, r->options);)
F2AS_CALL(sift_f2as_kll, F2AsKll,
	SiftColRel	ba = {.first = r->options};
	sift_f2_kll_validate(r->columns);
	sift_f2_kll_columns(r->relation, &ba, r->columns, r->settings);
)
F2AS_CALL(sift_f2as_skip_decl, F2AsSkipDecl, r->count = sift_skip_decl_take((const char **) r->declaration);)
F2AS_CALL(sift_f2as_proj_columns, F2AsProjColumns, *(SiftProjColumns *) r->columns = sift_proj_columns_of_store(r->store, r->spec);)
F2AS_CALL(sift_f2as_part_spec, F2AsPartSpec, sift_proj_part_spec(r->store, r->part, r->spec, r->columns);)
F2AS_CALL(sift_f2as_row_dead, F2AsRowDead, r->dead = sift_proj_sort_row_dead(r->scan, r->part, r->tid);)
F2AS_CALL(sift_f2as_read_open, F2AsReadOpen, r->reader = sift_proj_read_open(r->store, r->part, SIFT_PROJ_PART_ID);)
F2AS_CALL(sift_f2as_cursor_open, F2AsCursorOpen, r->cursor = sift_proj_cursor_on(r->reader, r->spec, false);)
F2AS_CALL(sift_f2as_cursor_next, F2AsCursorNext, r->found = sift_proj_cursor_next(r->cursor, (const SiftRowBuf **) &r->rows, &r->count);)
F2AS_CALL(sift_f2as_cursor_seek, F2AsCursorSeek, r->found = sift_proj_cursor_seek(r->cursor, r->key, r->position);)
F2AS_CALL(sift_f2as_cursor_close, F2AsCursorClose, sift_proj_cursor_close(r->cursor);)
F2AS_CALL(sift_f2as_seek_prepare, F2AsSeekPrepare, r->count = sift_agg_proj_seek_prepare(r->spec, r->relation, r->predicates, r->length, r->keys, (SiftKeyPred **) &r->result);)
F2AS_CALL(sift_f2as_proj_choose, F2AsProjChoose, *(SiftAggProjChoice *) r->choice = sift_agg_proj_ctx_choose(r->context, r->spec);)
F2AS_CALL(sift_f2as_served_gens, F2AsServedGens, r->generations = sift_agg_proj_served_gens(r->context, r->choice, &r->count);)
F2AS_CALL(sift_f2as_derived_spec, F2AsDerivedSpec, r->valid = sift_derived_proj_spec(r->relation, r->base, r->spec, r->options, false);)
F2AS_CALL(sift_f2as_derived_ready, F2AsDerivedReady,
	SiftColMetaPageData m = sift_col_meta_read(r->relation);
	r->ready = m.nderived_links != 0;
	if (r->ready || r->force)
	{
		sift_derived_ledger_read(r->relation, &m, r->ledger, r->strict);
		if (r->base != NULL)
		{
			SiftDerivedLinkHeader id = sift_derived_identity(r->base, r->relation);
			SiftDerivedLedger *l = r->ledger;
			r->ready = l->header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&id, &l->header);
		}
	}
)
F2AS_CALL(sift_f2as_note_unusable, F2AsNoteUnusable, sift_derived_note_unusable(r->relation, r->base, r->reason, "sift_proj");)
F2AS_CALL(sift_f2as_quarantine_guard, F2AsQuarantineGuard, r->allowed = sift_derived_quarantine_guard(r->relation, (void (*) (void *)) r->callback, r->state, CurrentMemoryContext, r->message);)
F2AS_CALL(sift_f2as_derived_base, F2AsDerivedBase, *(SiftDerivedBase *) r->base = sift_derived_base_of(r->relation, r->spec, r->ledger, r->context);)
F2AS_CALL(sift_f2as_horizon_guard, F2AsHorizonGuard, (r->release ? sift_horizon_read_unguard(r->relation, r->guarded) : (void) (r->guarded = sift_horizon_read_guard(r->relation)));)
F2AS_CALL(sift_f2as_refuse_candidate, F2AsRefuseCandidate, sift_agg_arm_candidate_refused("sift_proj", r->context, AGG_REFUSE_PREDICATE, r->candidate, false);)
F2AS_CALL(sift_f2as_quarantine_planned, F2AsQuarantinePlanned, sift_quarantine_planned(r->relation);)
F2AS_CALL(sift_f2as_quarantined, F2AsQuarantined, r->quarantined = sift_index_quarantined(r->relation);)
F2AS_CALL(sift_f2as_explain, F2AsExplain, (ExplainPropertyText("Derived Index", r->name, r->state), ExplainPropertyInteger("Projection Parts Used", NULL, r->parts, r->state));)
F2AS_CALL(sift_f2as_advice, F2AsAdvice, sift_stats_index_advice(r->relid, "sorted_projection_missing", r->rows, r->reason);)
F2AS_CALL(sift_f2as_prune, F2AsPrune, r->verdict = (int32) sift_store_granule_prune(r->store, r->granule, false, r->predicates, r->context);)
F2AS_CALL(sift_f2as_answered, F2AsAnswered, r->answered = sift_store_granule_answered(r->store, r->granule);)
F2AS_CALL(sift_f2as_raise_error, F2AsRaiseError, ereport(ERROR, (errcode(r->code), errmsg("%s", (const char *) r->message), r->hint ? errhint("%s", (const char *) r->hint) : 0));)
F2AS_CALL(sift_f2as_corrupt, F2AsCorrupt, SIFT_SEG_CORRUPT((Relation) r->relation, r->segment, "%s", (const char *) r->message);)
F2AS_CALL(sift_f2as_invariant, F2AsInvariant, SIFT_INVARIANT(false, "%s", (const char *) r->message);)
F2AS_CALL(sift_f2as_filter_action, F2AsFilterAction, r->accepted = ((bool (*) (void *, const void *)) r->callback)(r->context, r->filter);)
F2AS_CALL(sift_f2as_invoke, F2AsInvoke, ((void (*) (void *)) r->callback)(r->context);)
F2AS_CALL(sift_f2as_recheck, F2AsRecheck, r->accepted = ((SiftAggRecheck) r->callback)(r->context, r->tid);)
F2AS_CALL(sift_f2as_vet, F2AsVet, r->accepted = ((SiftAggSortVetFn) r->callback)(r->context, r->row, r->tid, r->recheck);)
F2AS_CALL(sift_f2as_consume, F2AsConsume, ((void (*) (void *, const void *)) r->callback)(r->context, r->row);)
F2AS_CALL(sift_f2as_sink, F2AsSink, r->accepted = ((SiftF2PartSink) r->callback)(r->context, r->part, r->last, r->result);)
F2AS_CALL(sift_f2as_compare, F2AsCompare, r->matched = ((bool (*) (void *, const void *, const void *)) r->callback)(r->context, r->left, r->right);)
F2AS_CALL(sift_f2as_lookup, F2AsLookup, r->result = (void *) ((const uint64 *(*) (void *, uint64, uint32)) r->callback)(r->context, r->key, r->index);)
F2AS_CALL(sift_f2as_unit, F2AsUnit, ((F2UnitFn) r->callback)(r->scan, r->relation, &(F2Unit) {r->entry, r->descriptor, r->pending, r->tail, r->manifest_version}, r->argument);)
F2AS_CALL(sift_f2as_row, F2AsRow, ((SiftAggRowFn) r->callback)(r->context, r->tid, r->row);)
SiftStatus sift_ile_jsonpath(uint64 arg0, void *arg1, JsonPathItem *arg2, JsonPathItem *arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			int32 len = 0;
			const char *sp = NULL;
			if (arg0 == 0) {
				JsonPath *jp = DatumGetJsonPathP(P(const Const, arg1)->constvalue);
				{
					out[0] = ((jp->header & JSONPATH_LAX) ? (jspInit(arg2, jp), 1) : 0);
					goto done;
				}
			}
			{
				out[0] = (arg0 == 1	  ? jspGetNext(P(JsonPathItem, arg1), arg2)
						  : arg0 == 2 ? (jspGetArg(P(JsonPathItem, arg1), arg2), 0)
						  : arg0 == 3 ? (jspGetLeftArg(P(JsonPathItem, arg1), arg2),
										 jspGetRightArg(P(JsonPathItem, arg1), arg3), 0)
									  : ((sp = (P(JsonPathItem, arg1)->type == jpiKey ||
												P(JsonPathItem, arg1)->type == jpiString)
												   ? jspGetString(P(JsonPathItem, arg1), &len)
												   : NULL),
										 p4(out, P(JsonPathItem, arg1)->type,
											jspHasNext(P(JsonPathItem, arg1)), U(sp), (uint64)len)));
				goto done;
			}
		}
	done:
		(void)0;
	); }
static uint64 json_literal(const JsonbValue *jbv, Lit *literal) {
	return (jbv->type != jbvString && jbv->type != jbvNumeric && jbv->type != jbvBool && jbv->type != jbvNull)
			   ? 0
			   : ((*literal = jbv->type == jbvString
								  ? (Lit){'s', jbv->val.string.val, jbv->val.string.len, NULL, false}
							  : jbv->type == jbvNumeric ? (Lit){'n', NULL, 0, jbv->val.numeric, false}
							  : jbv->type == jbvBool	? (Lit){'b', NULL, 0, NULL, jbv->val.boolean}
														: (Lit){'z', NULL, 0, NULL, false}),
				  1);
}
SiftStatus sift_ile_json_literal(const JsonbValue *arg0, Lit *arg1, uint64 *out) {
	out[0] = (json_literal(arg0, arg1));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_json_value(JsonPathItem *arg0, void *arg1, Lit *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			JsonPathItem *v = arg0;
			JsonbValue jv;
			int32 len = 0;
			const char *sp = NULL;
			if (jspHasNext(v)) {
				out[0] = (0);
				goto done;
			}
			if (v->type == jpiVariable) {
				out[0] = (arg1 != 0 &&
						  ((sp = jspGetString(v, &len)),
						   getKeyJsonValueFromContainer((JsonbContainer *)&P(const Jsonb, arg1)->root, sp,
														len, &jv) != NULL) &&
						  json_literal(&jv, arg2));
				goto done;
			}
			{
				out[0] =
					((v->type != jpiString && v->type != jpiNumeric && v->type != jpiBool &&
					  v->type != jpiNull)
						 ? 0
						 : ((sp = v->type == jpiString ? jspGetString(v, &len) : NULL),
							(*arg2 = v->type == jpiString	 ? (Lit){'s', sp, len, NULL, false}
									 : v->type == jpiNumeric ? (Lit){'n', NULL, 0, jspGetNumeric(v), false}
									 : v->type == jpiBool	 ? (Lit){'b', NULL, 0, NULL, jspGetBool(v)}
															 : (Lit){'z', NULL, 0, NULL, false}),
							1));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_json_key(JsonPathItem *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		JsonPathItem k, *v = arg0;
		int32 len = 0;
		const char *sp = NULL;
		out[0] = ((v->type == jpiCurrent && jspGetNext(v, &k) && k.type == jpiKey && !jspHasNext(&k))
					  ? ((sp = jspGetString(&k, &len)), U(pnstrdup(sp, len)))
					  : 0);
	); }

SiftStatus sift_ile_json_vars(Node *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Node *vars = sift_strip_relabel(arg0);
		Jsonb *jb = (IsA(vars, Const) && !((Const *)vars)->constisnull)
						? DatumGetJsonbP(((Const *)vars)->constvalue)
						: NULL;
		out[0] =
			(jb ? p2(out, JB_ROOT_IS_OBJECT(jb), JB_ROOT_IS_OBJECT(jb) && JB_ROOT_COUNT(jb) > 0 ? U(jb) : 0)
				: p2(out, 0, 0));
	); }

SiftStatus sift_ile_array_items(ArrayType *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ArrayType *a = arg0;
		int16 len;
		bool bv, *nl = NULL;
		char al;
		Datum *el = NULL;
		int cnt = 0;
		out[0] = (get_typlenbyvalalign(ARR_ELEMTYPE(a), &len, &bv, &al),
				  deconstruct_array(a, ARR_ELEMTYPE(a), len, bv, al, &el, &nl, &cnt),
				  p3(out, U(el), U(nl), (uint64)cnt));
	); }

SiftStatus sift_ile_array(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ArrayType *a = DatumGetArrayTypeP((Datum)arg0);
		out[0] = (p2(out, U(a), (Pointer)a != DatumGetPointer((Datum)arg0)));
	); }
SiftStatus sift_ile_param(const Param *arg0, void *arg1, void *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			const Param *p = arg0;
			Datum val = 0;
			bool nl = false;
			if (p->paramkind == PARAM_EXTERN) {
				out[0] = (arg1 == 0 ? 1
						  : !sift_agg_param_value(P(ParamListInfoData, arg1), p, &val, &nl)
							  ? 0
							  : ((out[1] = (uint64)val), nl ? 2 : 3));
				goto done;
			}
			if (p->paramkind != PARAM_EXEC || arg2 == 0 || !P(EState, arg2)->es_param_exec_vals) {
				out[0] = (p->paramkind == PARAM_EXEC && arg2 == 0);
				goto done;
			}
			if (P(EState, arg2)->es_param_exec_vals[p->paramid].execPlan)
				ExecSetParamPlan(P(EState, arg2)->es_param_exec_vals[p->paramid].execPlan,
								 GetPerTupleExprContext(P(EState, arg2)));
			{
				out[0] = ((out[1] = (uint64)P(EState, arg2)->es_param_exec_vals[p->paramid].value),
						  P(EState, arg2)->es_param_exec_vals[p->paramid].isnull ? 2 : 3);
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus
sift_ile_map(const void *arg0, uint64 arg1, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bytea *map = palloc(VARHDRSZ + (Size)arg1);
		SET_VARSIZE(map, VARHDRSZ + (Size)arg1);
		out[0] = (memcpy(VARDATA(map), arg0, (Size)arg1),
				  U(makeConst(BYTEAOID, -1, InvalidOid, -1, PointerGetDatum(map), false, false)));
	); }

SiftStatus sift_ile_compare(const FuncExpr *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const FuncExpr *f = arg0;
		Datum r = f->funcresulttype == TEXTOID
					  ? OidFunctionCall2(f->funcid, TimestampGetDatum((int64)arg2),
										 ((Const *)lsecond(f->args))->constvalue)
					  : OidFunctionCall2(f->funcid, ((Const *)linitial(f->args))->constvalue,
										 TimestampGetDatum((int64)arg2));
		int c = f->funcresulttype == TEXTOID
					? strcmp(TextDatumGetCString(r), TextDatumGetCString((Datum)arg1))
				: f->funcresulttype == NUMERICOID
					? DatumGetInt32(DirectFunctionCall2(numeric_cmp, r, (Datum)arg1))
					: (DatumGetFloat8(r) > DatumGetFloat8((Datum)arg1)) -
						  (DatumGetFloat8(r) < DatumGetFloat8((Datum)arg1));
		out[0] = ((uint64)(int64)((c > 0) - (c < 0)));
	); }

SiftStatus sift_ile_step(uint64 arg0, uint64 arg1, uint64 arg2, uint64 arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			static const char *const unit[] = {NULL, "year", "month", "day", "hour", "minute"};
			int w = (int)arg1;
			Timestamp x = (Timestamp)arg2;
			if (arg3 == 0) {
				out[0] = ((uint64)DatumGetTimestamp(
					DirectFunctionCall2((Oid)arg0 == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc,
										CStringGetTextDatum(unit[w]), TimestampGetDatum(x))));
				goto done;
			}
			Interval iv = {.time = w == 4	? USECS_PER_HOUR
								   : w == 5 ? USECS_PER_MINUTE
											: 0,
						   .day = w == 3,
						   .month = w == 1 ? 12 : w == 2};
			Timestamp step = DatumGetTimestamp(DirectFunctionCall2(
				(Oid)arg0 == TIMESTAMPOID ? timestamp_pl_interval : timestamptz_pl_interval,
				TimestampGetDatum(x), PointerGetDatum(&iv)));
			Timestamp next = DatumGetTimestamp(
				DirectFunctionCall2((Oid)arg0 == TIMESTAMPOID ? timestamp_trunc : timestamptz_trunc,
									CStringGetTextDatum(unit[w]), TimestampGetDatum(step)));
			{
				out[0] = ((uint64)(next > x ? next : step));
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_timestamp(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		struct pg_tm tm = {0};
		fsec_t fsec = 0;
		bool ok = timestamp2tm((int64)arg0, NULL, &tm, &fsec, NULL, NULL) == 0;
		p2(out, ok, (uint64)(int64)tm.tm_year);
	); }

SiftStatus
sift_ile_transitions(uint64 arg0, uint64 arg1, Timestamp *arg2, uint64 arg3, uint64 *out, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		{
			pg_time_t pt = timestamptz_to_time_t((int64)arg0), end = timestamptz_to_time_t((int64)arg1),
					  bnd = 0;
			long int bef = 0, aft = 0;
			int bdst = 0, adst = 0, n = 0;
			while (pt <= end &&
				   pg_next_dst_boundary(&pt, &bef, &bdst, &bnd, &aft, &adst, session_timezone) == 1 &&
				   bnd <= end)
			{
				if (aft < bef && n >= (int)arg3) {
					out[0] = ((uint64)(int64)-1);
					goto done;
				}
				pt = bnd, (aft < bef ? (void)(arg2[n++] = time_t_to_timestamptz(bnd)) : (void)0);
			}
			{
				out[0] = ((uint64)n);
				goto done;
			}
		}
	done:
		(void)0;
	); }

SiftStatus sift_ile_literal(const Const *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			if (arg1 == 4) {
				Jsonb *j = DatumGetJsonbP(arg0->constvalue);
				uint64 fl = (uint64)JB_ROOT_IS_OBJECT(j) | ((uint64)JB_ROOT_IS_SCALAR(j) << 1);
				{
					out[0] = (((Pointer)j != DatumGetPointer(arg0->constvalue) ? (pfree(j), fl) : fl));
					goto done;
				}
			}
			if (arg1 == 6) {
				RangeType *r = DatumGetRangeTypeP(arg0->constvalue);
				TypeCacheEntry *tc = lookup_type_cache(RangeTypeGetOid(r), TYPECACHE_RANGE_INFO);
				RangeBound lo, hi;
				bool em = false;
				if (!tc || !tc->rngelemtype || tc->rngelemtype->type_id != (Oid)arg2) {
					out[0] = (0);
					goto done;
				}
				{
					out[0] = (range_deserialize(tc, r, &lo, &hi, &em),
							  p4(out, 1,
								 (uint64)em | ((uint64)lo.infinite << 1) | ((uint64)lo.inclusive << 2) |
									 ((uint64)hi.infinite << 3) | ((uint64)hi.inclusive << 4) |
									 ((uint64)(!em && !lo.infinite && (Oid)arg2 == DATEOID &&
											   DATE_NOT_FINITE(DatumGetDateADT(lo.val)))
									  << 5) |
									 ((uint64)(!em && !hi.infinite && (Oid)arg2 == DATEOID &&
											   DATE_NOT_FINITE(DatumGetDateADT(hi.val)))
									  << 6),
								 (uint64)lo.val, (uint64)hi.val));
					goto done;
				}
			}
			{
				out[0] = (arg1 == 0	  ? p3(out, (uint64)(int64)DatumGetDateADT(arg0->constvalue),
										   DATE_IS_NOBEGIN(DatumGetDateADT(arg0->constvalue)),
										   DATE_IS_NOEND(DatumGetDateADT(arg0->constvalue)))
						  : arg1 == 1 ? p2(out, (uint64)DatumGetTimestamp(arg0->constvalue),
										   TIMESTAMP_NOT_FINITE(DatumGetTimestamp(arg0->constvalue)))
						  : arg1 == 2 ? p4(out, INTERVAL_NOT_FINITE(DatumGetIntervalP(arg0->constvalue)),
										   (uint64)(int64)DatumGetIntervalP(arg0->constvalue)->month,
										   (uint64)(int64)DatumGetIntervalP(arg0->constvalue)->day,
										   (uint64)DatumGetIntervalP(arg0->constvalue)->time)
						  : arg1 == 3 ? p2(out, !DATE_NOT_FINITE(GetSQLCurrentDate()),
										   (uint64)(int64)GetSQLCurrentDate())
									  : p2(out, U(VARDATA_ANY(DatumGetTextPP(arg0->constvalue))),
										   (uint64)VARSIZE_ANY_EXHDR(DatumGetTextPP(arg0->constvalue))));
				goto done;
			}
		}
	done:
		(void)0;
	); }
SiftStatus sift_ile_bytes(void *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const struct varlena *v = (const struct varlena *)DatumGetByteaPP(P(const Const, arg0)->constvalue);
		out[0] = (p2(out, U(VARDATA_ANY(v)), (uint64)VARSIZE_ANY_EXHDR(v)));
	); }

SiftStatus sift_ile_packed(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const struct varlena *v = pg_detoast_datum_packed((struct varlena *)DatumGetPointer((Datum)arg0));
		out[0] = (p2(out, U(VARDATA_ANY(v)), (uint64)VARSIZE_ANY_EXHDR(v)));
	); }

SiftStatus sift_ile_const_info(const Const *arg0, uint64 *out) {
	out[0] =
		(p3(out, arg0->consttype, arg0->constisnull,
			arg0->constisnull ? 0
			: arg0->constbyval
				? (uint64)arg0->constvalue
				: (uint64)DatumGetUInt32(hash_bytes((const unsigned char *)DatumGetPointer(arg0->constvalue),
													datumGetSize(arg0->constvalue, false, arg0->constlen)))));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_hash(const String *arg0, uint64 *out) {
	out[0] = ((uint64)DatumGetUInt32(hash_bytes((const unsigned char *)arg0->sval, strlen(arg0->sval))));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_int_key(uint64 arg0, uint64 arg1, uint64 *out) {
	out[0] = ((uint64)sift_int_key((Oid)arg0, (Datum)arg1));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_const_string(const Const *arg0, uint64 *out) {
	out[0] = (U(arg0->constisnull ? NULL : DatumGetTextPP(arg0->constvalue)));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_text(const Const *arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(TextDatumGetCString(arg0->constvalue)))); }
SiftStatus sift_ile_uuid(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(out[0] = (U(DatumGetUUIDP((Datum)arg0)->data))); }
SiftStatus sift_ile_const_value(const Const *arg0, uint64 *out) {
	out[0] = ((uint64)arg0->constvalue);
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_time_limits(uint64 *out) {
	out[0] = (p6(out, (uint64)(int64)(DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE),
				 (uint64)(int64)(DATE_END_JULIAN - POSTGRES_EPOCH_JDATE - 1),
				 (uint64)(int64)(TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE - 1), (uint64)USECS_PER_DAY,
				 (uint64)MIN_TIMESTAMP, (uint64)END_TIMESTAMP));
	return SIFT_STATUS_OK;
}
SiftStatus sift_ile_commute(uint64 arg0, uint64 *out) {
	out[0] = ((uint64)BTCommuteStrategyNumber((StrategyNumber)arg0));
	return SIFT_STATUS_OK;
}
