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

static inline const char * sift_vstr_bytes(const SiftStrView *v) { return v->len <= 12 ? (const char *) v + 4 : v->u.ptr; }
static inline bool sift_int_pair(Oid coltype, Oid argtype) { return (coltype == INT2OID || coltype == INT4OID || coltype == INT8OID) && (argtype == INT2OID || argtype == INT4OID || argtype == INT8OID); }
static inline bool sift_proj_sort_row_dead(const SiftPendDelIndex *dv_dead, const SiftPendDelIndex *pend, uint64 tid) {
	return (dv_dead != NULL && sift_pdel_idx_has(dv_dead, tid)) || (pend != NULL && sift_pdel_idx_has(pend, tid));
}
static inline void sift_f2_scan_emit_tid(IndexScanDesc scan, F2Scan *s, uint64 t) {
	sift_f2_tid_set(&scan->xs_heaptid, t >> 1);
	scan->xs_recheck = (t & 1) != 0;
	if (scan->xs_want_itup)
		scan->xs_hitup = sift_f2_returned_tuple(scan, s);
}

typedef struct F2AsDpredCtx {
	AttrNumber	attno;
	Oid			vartype, collid;
	int32		typmod;
} F2AsDpredCtx;

extern SiftStatus sift_r3_rs_sort_part_next(void *arg, uint64 *tid, const SiftCell **row, bool *r, SiftErrBuf *err);
extern void sift_r3_rs_cb_dispatch(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
extern SiftStrView sift_f2_agg_text_view(const ColView *cv, int r, bool copy);
extern const SiftCardStatsView *sift_f2_agg_card_view(Oid relid, bool require);
extern void sift_agg_input_init_rel(SiftAggInput *in, Relation rel);
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);
extern bool sift_agg_json_member(const Expr *e, bool text_out, const Var **doc, const char **key);
extern bool sift_text_bytes_equal(Oid collid);

static bool f2as_sort_part_next_cb(void *a, uint64 *t, const SiftCell **row) {
	bool		r = false;
	SIFT_RS_CALL(NULL, sift_r3_rs_sort_part_next(a, t, row, &r, &_sift_eb));
	return r;
}
static void f2as_rest_sink_cb(void *a, const SiftF2Batch *b) { sift_r3_rs_cb_dispatch(0, a, (void *) (uintptr_t) b, NULL, NULL, 0); }
static void f2as_proj_pick_cb(void *a) { sift_r3_rs_cb_dispatch(7, a, NULL, NULL, NULL, 0); }
static void f2as_proj_src_cb(void *a) { sift_r3_rs_cb_dispatch(8, a, NULL, NULL, NULL, 0); }
static Node * f2as_dpred_mut(Node *n, void *c) {
	const F2AsDpredCtx *ctx = c;
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varattno == ctx->attno && ((const Var *) n)->varlevelsup == 0) {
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
static void f2as_limits(const Query *query, void **out) {
	out[0] = query->limitCount;
	out[1] = query->limitOffset;
}
static void f2as_index_info(SiftF2AsPgReq *r) {
	const IndexOptInfo *ix = r->p[0];

	r->u32[0] = ix->indexoid;
	r->u32[1] = ix->relam;
	r->b[0] = ix->hypothetical;
	r->b[2] = ix->indpred == NIL;
	r->b[1] = r->b[2] || ix->predOK;
	r->i32[1] = ix->ncolumns;
	r->p[1] = ix->indexkeys;
}

#define F2AS_READ(name, ...) \
	SiftStatus name(SiftF2AsPgReq *r, SiftErrBuf *err) \
	{ __VA_ARGS__ return SIFT_STATUS_OK; }

#define F2AS_CALL(name, ...) \
	SiftStatus name(SiftF2AsPgReq *r, SiftErrBuf *err) \
	{ \
	    SiftStatus st; \
	    SIFT_HOST_TRY(err, st) { __VA_ARGS__ } \
	    SIFT_HOST_CATCH(); \
	    return st; \
	}

F2AS_CALL(sift_f2as_tuple_desc, r->p[0] = CreateTemplateTupleDesc(r->i32[1]);)
F2AS_CALL(sift_f2as_tuple_entry, TupleDescInitEntry(r->p[0], (AttrNumber) r->i32[1], r->p[1], r->u32[0], r->i32[2], r->i32[3]);)
F2AS_CALL(sift_f2as_tuple_finalize, sift_tupdesc_finalize(r->p[0]);)
F2AS_CALL(sift_f2as_slot_create, r->p[1] = MakeSingleTupleTableSlot(r->p[0], r->b[0] ? &TTSOpsMinimalTuple : &TTSOpsVirtual);)
F2AS_CALL(sift_f2as_slot_drop, ExecDropSingleTupleTableSlot(r->p[0]);)
F2AS_CALL(sift_f2as_slot_action, (r->i32[1] == 0   ? ExecClearTuple(r->p[0])
								  : r->i32[1] == 1 ? (void) ExecStoreVirtualTuple(r->p[0])
								  : r->i32[1] == 2 ? (void) ExecStoreMinimalTuple(r->p[1], r->p[0], false)
								  : r->i32[1] == 3 ? (void) ExecCopySlot(r->p[0], r->p[1])
												   : slot_getallattrs(r->p[0]));)
F2AS_CALL(sift_f2as_slot_copy, r->p[1] = ExecCopySlotMinimalTuple(r->p[0]);)
F2AS_CALL(sift_f2as_slot_attr, r->u64[0] = (uint64) slot_getattr(r->p[0], (AttrNumber) r->i32[1], &r->b[0]);)
F2AS_CALL(sift_f2as_tuple_form, r->p[3] = r->b[0] ? (void *) index_form_tuple(r->p[0], r->p[1], r->p[2]) : (void *) heap_form_tuple(r->p[0], r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_tuple_free, heap_freetuple(r->p[0]);)
F2AS_READ(sift_f2as_slot_info,
	TupleTableSlot *s = r->p[0];
	r->p[1] = s->tts_tupleDescriptor;
	r->p[2] = s->tts_values;
	r->p[3] = s->tts_isnull;
	r->i32[1] = s->tts_tupleDescriptor->natts;
)
F2AS_READ(sift_f2as_attr_info,
	Form_pg_attribute a = TupleDescAttr((TupleDesc) r->p[0], r->i32[1]);
	r->u32[0] = a->atttypid;
	r->i32[2] = a->atttypmod;
	r->i32[3] = a->attndims;
	r->i32[4] = a->attlen;
	r->b[0] = a->attbyval;
	r->b[1] = a->attisdropped;
	r->p[1] = NameStr(a->attname);
	r->p[2] = a;
	r->i32[5] = ((TupleDesc) r->p[0])->natts;
)

F2AS_CALL(sift_f2as_sort_begin, r->p[5] = tuplesort_begin_heap(r->p[0], r->i32[1], r->p[1], r->p[2], r->p[3], r->p[4], r->i32[2], NULL, TUPLESORT_RANDOMACCESS);)
F2AS_CALL(sift_f2as_sort_put, tuplesort_puttupleslot(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_sort_get, r->b[1] = tuplesort_gettupleslot(r->p[0], r->b[0], false, r->p[1], NULL);)
F2AS_CALL(sift_f2as_sort_action, (r->i32[1] == 0   ? tuplesort_performsort
								  : r->i32[1] == 1 ? tuplesort_rescan
								  : r->i32[1] == 2 ? tuplesort_markpos
								  : r->i32[1] == 3 ? tuplesort_restorepos
												   : tuplesort_end)(r->p[0]);)

F2AS_CALL(sift_f2as_index_scan,
	IndexScanDesc sc = RelationGetIndexScan(r->p[0], r->i32[1], r->i32[2]);
	sift_quarantine_net(r->p[0], sift_meta_peek_format(r->p[0]).flags);
	SIFT_COL_OPEN_GATE();
	r->p[1] = sc;
)
F2AS_CALL(sift_f2as_ioss_take, r->b[0] = sift_col_ioss_take(r->p[0], &r->b[1], &r->b[2], r->p[1]);)
F2AS_CALL(sift_f2as_snapshot,
	Snapshot	sn = r->p[0];
	r->b[0] = sn && IsMVCCSnapshot(sn);
	r->u32[0] = sn ? sn->curcid : 0;
	r->u32[1] = GetCurrentCommandId(false);
	r->b[1] = IsolationIsSerializable();
	r->b[2] = ActiveSnapshotSet();
	r->p[1] = r->b[2] ? GetActiveSnapshot() : GetTransactionSnapshot();
	r->b[3] = r->p[1] && r->p[2] && r->b[1] && CheckForSerializableConflictOutNeeded(r->p[2], r->p[0]);
)
F2AS_CALL(sift_f2as_interrupts, CHECK_FOR_INTERRUPTS();)
F2AS_CALL(sift_f2as_visibility, r->u32[1] = visibilitymap_get_status(r->p[0], r->u32[0], r->p[1]);)
F2AS_READ(sift_f2as_stat_add, sift_stat_add((SiftStat) r->i32[1], r->i64[0]);)
F2AS_READ(sift_f2as_scan_stat,
	if (r->i32[1] == 0)
		F2_STAT_ADD(zone_skipped, r->u64[0]);
	else if (r->i32[1] == 1)
		F2_STAT_ADD(strides_pruned, r->u64[0]);
	else if (r->i32[1] == 2)
		F2_STAT(partitions_time_skipped);
	else if (r->i32[1] == 3)
		F2_STAT_ADD(parts_time_skipped, r->u64[0]);
	else if (r->i32[1] == 4)
		F2_STAT_ADD(prefetched, r->u64[0]);
	else if (r->i32[1] == 5)
		sift_stat_add(SIFT_STAT_ROWS_DIRTY, (int64) r->u64[0]);
)
F2AS_CALL(sift_f2as_scan_gate, SIFT_F2_GATE(SIFT_F2_GATE_PROJ_SCAN_REST);)
F2AS_READ(sift_f2as_costs,
	r->f64[0] = seq_page_cost;
	r->f64[1] = random_page_cost;
	r->f64[2] = cpu_tuple_cost;
	r->f64[3] = cpu_operator_cost;
	r->u64[0] = (uint64) work_mem;
	r->u64[1] = (uint64) sift_mem_raw_bytes(SIFT_BUDGET_WORK_MEM);
	r->i32[1] = sift_limit(int_digits, SIFT_COL_MAX_SCALE);
	r->i32[2] = sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX);
	r->p[0] = (void *) f2as_sort_part_next_cb;
	r->p[1] = (void *) f2as_rest_sink_cb;
	r->p[2] = (void *) f2as_proj_pick_cb;
	r->p[3] = (void *) f2as_proj_src_cb;
	r->p[4] = (void *) &sift_agg_proj_sort_path_methods;
)
F2AS_READ(sift_f2as_index_cost, r->f64[0] = cpu_index_tuple_cost;)

F2AS_CALL(sift_f2as_scan_count, sift_f2_scan_count(r->p[0]);)
F2AS_CALL(sift_f2as_scan_collect, sift_f2_scan_collect(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_emit_tid, sift_f2_scan_emit_tid(r->p[0], r->p[1], r->u64[0]);)
F2AS_CALL(sift_f2as_scan_append, r->i32[2] = sift_f2_scan_append_ext(r->p[0], r->i32[1]);)
F2AS_CALL(sift_f2as_scan_plan, r->p[2] = (void *) sift_f2_scan_plan_get(r->p[0], r->p[1]);)
F2AS_READ(sift_f2as_scan_bound, r->i32[1] = r->b[0] ? sift_f2_first_reaching(r->p[0], r->p[1]) : sift_f2_last_overlapping(r->p[0], r->i32[2], r->p[1]);)
F2AS_READ(sift_f2as_select_entry, r->b[0] = sift_f2_select_entry(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4]);)
F2AS_READ(sift_f2as_entry_time, r->b[0] = sift_f2_entry_meets_time(r->p[0], r->p[1]);)
F2AS_READ(sift_f2as_part_time, r->b[0] = sift_f2_part_meets_time(r->p[0], r->p[1]);)
F2AS_READ(sift_f2as_part_overlap, r->b[0] = sift_f2_part_overlaps(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_part_wanted, r->b[0] = sift_f2_part_wanted(r->p[0], r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_slab_wanted, r->b[0] = sift_f2_slab_wanted(r->p[0], r->p[1], r->p[2], r->p[3]);)
F2AS_READ(sift_f2as_bounds_wanted, r->b[0] = sift_f2_l0_bounds_wanted(r->p[0], r->p[1], r->p[2], sift_f2_spec_key_sig(r->p[3]));)
F2AS_CALL(sift_f2as_key_set, r->b[0] = sift_f2_key_set(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3]);)
F2AS_CALL(sift_f2as_key_union, sift_f2_key_set_union(r->p[0], r->p[1], r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_time_window, r->b[0] = sift_f2_time_window(r->p[0], r->p[1], r->i32[1], r->p[2]);)
F2AS_CALL(sift_f2as_key_plan, sift_f2_key_plan(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3], r->p[4]);)
F2AS_CALL(sift_f2as_rel_key_spec, r->b[0] = sift_f2_rel_key_spec(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_row_bound, sift_key_plan_row_bound(r->p[0], r->p[1], (SiftKeyOp) r->u32[0], r->p[2], r->i32[1]);)
F2AS_CALL(sift_f2as_build_keys, sift_key_plan_build(r->p[0], r->p[1], r->i32[1], r->p[2]);)
F2AS_CALL(sift_f2as_order_matches, r->b[0] = sift_f2_native_order_matches(r->p[0]);)
F2AS_CALL(sift_f2as_drain, sift_f2_stream_drain(r->p[0], (void (*) (F2Scan *, uint64)) r->p[1]);)
F2AS_CALL(sift_f2as_compile_preds, compile_preds(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_scan_slab, scan_slab(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->u32[0], r->p[5], r->p[6]);)
F2AS_CALL(sift_f2as_scan_span, scan_span(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->u32[0], r->u32[1], r->p[5], r->p[6]);)
F2AS_CALL(sift_f2as_open_slot, r->b[0] = part_open_slot(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->u64[0], r->p[6], r->p[7], PG_UINT32_MAX, r->p[8]);)
F2AS_CALL(sift_f2as_note_parts, sift_f2_maint_note_parts(r->p[0], r->p[1], r->i32[1], r->b[0]);)
#ifdef SIFT_TESTING
F2AS_CALL(sift_f2as_invalidate, sift_col_test_inval(r->p[0]);)
#else
F2AS_READ(sift_f2as_invalidate, (void) r;)
#endif
F2AS_CALL(sift_f2as_scan_preds, r->b[0] = scan_preds(r->p[0], r->p[1], r->p[2]);)

F2AS_CALL(sift_f2as_values_datum, r->u64[0] = (uint64) sift_col_values_datum(r->p[0], r->u32[0], (int16) r->i32[1], r->b[0], r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_numeric_exception, r->u64[0] = (uint64) sift_f2_view_numeric_exception(r->p[0], r->i32[1]);)
F2AS_CALL(sift_f2as_key_numeric, r->u64[0] = (uint64) sift_col_key_numeric(r->i32[1], r->i64[0]);)
F2AS_CALL(sift_f2as_numeric_leaf, r->b[0] = sift_col_numeric_leaf_key(r->i32[1], (Datum) r->u64[0], &r->i64[0]);)
F2AS_CALL(sift_f2as_numeric_bounds,
	r->b[0] = sift_col_numeric_key_fits(r->i32[1], (Datum) r->u64[0]);
	if (r->b[0]) {
		r->i64[0] = sift_col_numeric_key(r->i32[1], (Datum) r->u64[0], SIFT_COL_ROUND_DOWN);
		r->i64[1] = sift_col_numeric_key(r->i32[1], (Datum) r->u64[0], SIFT_COL_ROUND_UP);
	}
)
F2AS_CALL(sift_f2as_bare_datum, r->u64[0] = (uint64) sift_f2_bare_datum_of(r->u32[0], r->p[0], r->u32[1], r->p[1]);)
F2AS_CALL(sift_f2as_jsonb_datum,
	JsonbValue	v = {.type = jbvNull};
	if (r->b[0]) {
		SiftStrView sv = sift_f2_agg_text_view(r->p[0], r->i32[1], false);
		v = (JsonbValue) {.type = jbvString, .val.string = {.len = sv.len, .val = (char *) sift_vstr_bytes(&sv)}};
	}
	r->u64[0] = (uint64) JsonbPGetDatum(JsonbValueToJsonb(&v));
)
F2AS_CALL(sift_f2as_text_datum, r->u64[0] = (uint64) PointerGetDatum(cstring_to_text_with_len(r->p[0], r->i32[1]));)
F2AS_CALL(sift_f2as_detoast,
	struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) r->u64[0]));
	r->p[0] = VARDATA_ANY(t);
	r->u32[0] = (uint32) VARSIZE_ANY_EXHDR(t);
	r->u32[1] = (uint32) VARSIZE_ANY(t);
)
F2AS_CALL(sift_f2as_copy_datum, r->u64[1] = (uint64) datumCopy((Datum) r->u64[0], r->b[0], (int16) r->i32[1]);)
F2AS_READ(sift_f2as_fetch_attr, r->u64[1] = (uint64) fetch_att(r->p[0], true, r->i32[1]);)
F2AS_CALL(sift_f2as_scalar_datum, r->u64[0] = (uint64) sift_derived_scalar_datum(r->p[0], r->p[1], r->i32[1], *(const SiftCell *) r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_array_info,
	ArrayType  *a = DatumGetArrayTypeP((Datum) r->u64[0]);
	r->u32[0] = ARR_ELEMTYPE(a);
	r->i32[1] = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
	if (r->b[0])
		sift_store_deconstruct_array(a, r->u32[1], r->p[0], r->p[1], &r->i32[2]);
)
F2AS_CALL(sift_f2as_array_make, r->p[1] = construct_array(r->p[0], r->i32[1], r->u32[0], (int) r->i32[2], r->b[0], (char) r->i32[3]);)
F2AS_CALL(sift_f2as_key_value, key_value(r->u32[0], -1, (Datum) r->u64[0], r->p[0]);)
F2AS_CALL(sift_f2as_numeric_datum, r->u64[0] = (uint64) NumericGetDatum(DatumGetNumeric((Datum) r->u64[0]));)

F2AS_CALL(sift_f2as_type_oid, r->u32[1] = r->i32[1] == 0   ? getBaseType(r->u32[0])
										  : r->i32[1] == 1 ? exprType(r->p[0])
										  : r->i32[1] == 2 ? get_commutator(r->u32[0])
										  : r->i32[1] == 3 ? get_negator(r->u32[0])
										  : r->i32[1] == 4 ? get_opcode(r->u32[0])
										  : r->i32[1] == 5 ? get_opclass_family(r->u32[0])
										  : r->i32[1] == 6 ? get_opclass_input_type(r->u32[0])
										  : r->i32[1] == 7 ? GetDefaultOpClass(r->u32[0], BTREE_AM_OID)
										  : r->i32[1] == 8 ? sift_default_btree_opclass(r->u32[0])
										  : r->i32[1] == 9 ? sift_default_btree_opfamily(r->u32[0])
														   : get_array_type(r->u32[0]);)
F2AS_CALL(sift_f2as_strategy, r->i32[1] = get_op_opfamily_strategy(r->u32[0], r->u32[1]);)
F2AS_CALL(sift_f2as_op_properties, get_op_opfamily_properties(r->u32[0], r->u32[1], false, &r->i32[1], &r->u32[2], &r->u32[3]);)
F2AS_CALL(sift_f2as_family_member, r->u32[3] = get_opfamily_member(r->u32[0], r->u32[1], r->u32[2], (int16) r->i32[1]);)
F2AS_CALL(sift_f2as_type_cache,
	TypeCacheEntry *t = lookup_type_cache(r->u32[0], TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR);
	r->u32[1] = t->btree_opf;
	r->u32[2] = t->btree_opintype;
	r->u32[3] = t->eq_opr;
)
F2AS_CALL(sift_f2as_type_layout,
	int16		el;
	char		ea;
	get_typlenbyvalalign(r->u32[0], &el, &r->b[0], &ea);
	r->i32[1] = el;
	r->i32[2] = (int32) ea;
)
F2AS_CALL(sift_f2as_private_strategy, r->i32[1] = sift_agg_qual_private_strategy(r->u32[0], r->u32[1]);)
F2AS_CALL(sift_f2as_comparable, r->b[0] = r->b[1] ? sift_text_bytes_equal(r->u32[0]) : sift_int_pair(r->u32[0], r->u32[1]);)
F2AS_CALL(sift_f2as_attr_type, get_atttypetypmodcoll(r->u32[0], (AttrNumber) r->i32[1], &r->u32[1], &r->i32[2], &r->u32[2]);)
F2AS_CALL(sift_f2as_attr_number, r->i32[1] = get_attnum(r->u32[0], r->p[0]);)
F2AS_CALL(sift_f2as_catalog_name,
		  r->p[1] = r->i32[1] == 0	 ? (void *) get_rel_name(r->u32[0])
					: r->i32[1] == 1 ? (void *) get_attname(r->u32[0], (AttrNumber) r->i32[2], false)
					: r->i32[1] == 2 ? (void *) quote_identifier(r->p[0])
					: r->i32[1] == 3
						? (void *) quote_qualified_identifier(get_namespace_name(get_rel_namespace(r->u32[0])),
															  get_rel_name(r->u32[0]))
						: (void *) quote_literal_cstr(r->p[0]);)
F2AS_CALL(sift_f2as_col_type, r->u32[1] = (uint32) sift_col_type_of_oid(r->u32[0]);)

F2AS_READ(
	sift_f2as_node_info, const Node *n = r->p[0]; if (n != NULL) {
		r->i32[1] = IsA(n, OpExpr)				? 1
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
		if (r->i32[1] == 1)
			(r->u32[0] = ((const OpExpr *) n)->opno, r->u32[1] = ((const OpExpr *) n)->inputcollid, r->p[1] = ((const OpExpr *) n)->args);
		else if (r->i32[1] == 2)
			(r->u32[0] = ((const FuncExpr *) n)->funcid, r->u32[1] = ((const FuncExpr *) n)->funcresulttype, r->p[1] = ((const FuncExpr *) n)->args);
		else if (r->i32[1] == 3) {
			const Var  *v = (const Var *) n;
			r->u32[0] = v->varno;
			r->i32[2] = v->varattno;
			r->u32[1] = v->varlevelsup;
			r->u32[2] = v->vartype;
			r->u32[3] = v->varcollid;
		}
		else if (r->i32[1] == 4)
			(r->u32[0] = ((const Const *) n)->consttype, r->b[0] = ((const Const *) n)->constisnull, r->u64[0] = (uint64) ((const Const *) n)->constvalue);
		else if (r->i32[1] == 5 || r->i32[1] == 6)
			r->p[1] = ((const BoolExpr *) n)->args;
		else if (r->i32[1] == 7)
			(r->p[1] = ((const NullTest *) n)->arg, r->b[0] = ((const NullTest *) n)->nulltesttype == IS_NULL);
		else if (r->i32[1] == 8)
			(r->u32[0] = ((const ScalarArrayOpExpr *) n)->opno, r->u32[1] = ((const ScalarArrayOpExpr *) n)->inputcollid, r->p[1] = ((const ScalarArrayOpExpr *) n)->args);
		else if (r->i32[1] == 9) {
			const CaseExpr *ce = (const CaseExpr *) n;
			r->p[1] = ce->arg;
			r->p[2] = ce->args;
			r->p[3] = ce->defresult;
			if (list_length(ce->args) == 1) {
				const CaseWhen *cw = linitial_node(CaseWhen, ce->args);
				r->p[4] = cw->expr;
				r->p[5] = cw->result;
			}
		}
		else if (r->i32[1] == 10)
			(r->u32[0] = ((const CoerceViaIO *) n)->resulttype, r->p[1] = ((const CoerceViaIO *) n)->arg);
		else if (r->i32[1] == 11)
			r->p[1] = (void *) ((const CustomPath *) n)->methods;
	})
F2AS_READ(sift_f2as_rel_info,
	const RelOptInfo *rel = r->p[0];
	r->p[1] = rel->indexlist;
	r->p[2] = rel->pathlist;
	r->p[3] = rel->baserestrictinfo;
	r->u32[0] = rel->relid;
	r->f64[0] = rel->rows;
)
F2AS_READ(sift_f2as_index_info, f2as_index_info(r);)
F2AS_READ(sift_f2as_planner_keys,
	const PlannerInfo *rt = r->p[0];
	r->p[1] = rt->query_pathkeys;
	f2as_limits(rt->parse, &r->p[2]);
)
F2AS_READ(sift_f2as_path_key,
	const PathKey *pk = r->p[0];
	r->p[1] = pk->pk_eclass->ec_members;
	r->u32[0] = pk->pk_eclass->ec_collation;
	r->u32[1] = pk->pk_opfamily;
	r->b[0] = sift_pathkey_descending(pk);
	r->b[1] = pk->pk_nulls_first;
	r->p[2] = list_length(pk->pk_eclass->ec_members) > 0 ? ((const EquivalenceMember *) linitial(pk->pk_eclass->ec_members))->em_expr : NULL;
)
F2AS_READ(sift_f2as_restriction, r->p[1] = ((const RestrictInfo *) r->p[0])->clause;)
F2AS_READ(sift_f2as_string_value, r->p[1] = (void *) strVal(r->p[0]);)
F2AS_READ(sift_f2as_limits, f2as_limits(r->p[0], &r->p[1]);)

F2AS_CALL(sift_f2as_make_var, r->p[1] = makeVar(1, (AttrNumber) r->i32[1], r->u32[0], r->i32[2], r->u32[1], 0);)
F2AS_CALL(sift_f2as_null_test, r->p[1] = makeNode(NullTest), ((NullTest *) r->p[1])->arg = r->p[0], ((NullTest *) r->p[1])->nulltesttype = r->b[0] ? IS_NULL : IS_NOT_NULL, ((NullTest *) r->p[1])->location = -1;)
F2AS_CALL(sift_f2as_relabel, r->p[1] = makeRelabelType(r->p[0], r->u32[0], -1, r->u32[1], COERCE_IMPLICIT_CAST);)
Const * sift_f2as_make_const(Oid typ, Oid coll, int len, uint64 value, bool byval, SiftErrBuf *err) { F2AGG_TRY_RET(err, Const *, NULL, makeConst(typ, -1, coll, len, (Datum) value, false, byval)); }

F2AS_CALL(sift_f2as_op_clause, r->p[2] = make_opclause(r->u32[0], BOOLOID, false, r->p[0], r->p[1], InvalidOid, r->u32[1]);)
F2AS_CALL(sift_f2as_bool_not, r->p[1] = makeBoolExpr(NOT_EXPR, list_make1(r->p[0]), -1);)
F2AS_CALL(sift_f2as_scalar_array,
	ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
	*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = r->u32[0], .opfuncid = get_opcode(r->u32[0]), .useOr = r->b[0], .inputcollid = r->u32[1], .args = list_make2(r->p[0], r->p[1]), .location = -1};
	r->p[2] = sa;
)
F2AS_CALL(sift_f2as_implied, r->b[0] = predicate_implied_by(list_make1(r->p[0]), r->p[1], false);)
F2AS_CALL(sift_f2as_immutable, r->b[0] = !contain_var_clause(r->p[0]) && !contain_volatile_functions(r->p[0]) && !contain_subplans(r->p[0]);)
F2AS_CALL(sift_f2as_estimate, r->p[2] = estimate_expression_value(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_varattnos, pull_varattnos(r->p[0], 1, r->p[1]);)
F2AS_CALL(sift_f2as_mutate, r->p[1] = f2as_dpred_mut(r->p[0], &(F2AsDpredCtx) {(AttrNumber) r->i32[1], r->u32[0], r->u32[1], r->i32[2]});)
F2AS_CALL(sift_f2as_init_expr, r->p[1] = ExecInitExpr(r->p[0], NULL);)
F2AS_CALL(sift_f2as_eval_expr, r->u64[0] = (uint64) (r->b[1] ? ExecEvalExprSwitchContext(r->p[0], r->p[1], &r->b[0]) : ExecEvalExpr(r->p[0], r->p[1], &r->b[0]));)
F2AS_CALL(sift_f2as_create_context,
	ExprContext *ec = CreateStandaloneExprContext();
	ParamListInfo pli = makeParamList(1);
	pli->params[0] = (ParamExternData) {.value = (Datum) 0, .isnull = true, .pflags = PARAM_FLAG_CONST, .ptype = r->u32[0]};
	ec->ecxt_param_list_info = pli;
	r->p[0] = ec;
	r->p[1] = pli;
) F2AS_CALL(sift_f2as_reset_context, (r->b[0] ? FreeExprContext((ExprContext *) r->p[0], true) : ResetExprContext((ExprContext *) r->p[0]));) void sift_f2as_set_param(ParamListInfo pli, uint64 value) {
	pli->params[0].isnull = false;
	pli->params[0].value = (Datum) value;
}

F2AS_CALL(sift_f2as_shape_test,
	SiftColWTest t;
	const SiftColPred *alt[2];
	int			n[2];
	sift_col_shape_test(r->p[0], r->u32[0], r->i32[1], (Datum) r->u64[0], CurrentMemoryContext, &t);
	r->i32[2] = sift_colw_alts(&t, alt, n);
	r->p[1] = (void *) alt[0];
	r->i32[3] = n[0];
)
F2AS_CALL(sift_f2as_zone_empty,
	SiftCardZone z = sift_card_zone(r->p[0], r->i32[1], r->u32[0]), h = sift_card_zone(r->p[0], r->i32[2], r->u32[0]);
	SiftZone	zn = {.min = z.min, .max = z.max, .nnull = z.nnull};
	r->b[0] = z.nnull <= h.nnull && sift_f2_zone_verdict(r->p[1], r->p[2], &zn, ((const SiftCardStatsView *) r->p[0])->sample[r->u32[0]].nrows, false, NULL) == Z_NONE;
)
F2AS_CALL(sift_f2as_card_view, r->p[0] = (void *) sift_f2_agg_card_view(r->u32[0], r->b[0]);)
F2AS_CALL(sift_f2as_init_input, sift_agg_input_init_rel(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_time_bound, r->b[0] = sift_agg_time_bound_of(r->p[0], SIFT_AGG_BQ_RELID, r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_eval_const, r->b[0] = sift_f2_agg_eval_const_or_runtime(r->p[0], r->p[1], (Datum *) &r->u64[0], &r->b[1]);)
F2AS_CALL(sift_f2as_json_member, r->b[0] = sift_agg_json_member(r->p[0], r->b[1], (const Var **) &r->p[1], (const char **) &r->p[2]);)
F2AS_CALL(sift_f2as_member_col,
	SiftAggCol	col = sift_agg_member_col(r->p[0], (AttrNumber) r->i32[1]);
	r->i32[2] = col.attno;
	r->u32[0] = col.typid;
	r->b[0] = col.jsonb_cast;
	r->p[1] = sift_agg_member_path(r->p[0], col.jmember);
)
F2AS_CALL(sift_f2as_json_keys, sift_agg_json_append_scankeys(r->p[0], r->u32[0], true, r->p[1], &r->i32[1]);)
F2AS_CALL(sift_f2as_col_preds,
	ColKeys    *ck = r->p[2];
	r->b[0] = sift_col_key_preds(r->p[0], r->i32[1], ck, r->p[1]);
	r->b[1] = ck->recheck;
	r->i32[2] = r->b[0] ? sift_f2_net_lane_preds(ck->defs, r->p[1], sift_col_preds_keep(r->p[1], r->i32[1])) : 0;
)
F2AS_CALL(sift_f2as_or_consts, r->p[1] = (void *) sift_col_or_consts(r->p[0], &r->u32[0], (Datum **) &r->p[2], &r->i32[1]);)

F2AS_CALL(sift_f2as_parse_scope, r->p[2] = sift_scope_parse(r->p[0], (const char **) &r->p[1]);)
F2AS_CALL(sift_f2as_schema_create, r->p[2] = sift_cschema_create(r->p[0], r->p[1], r->i32[1]);)
F2AS_CALL(sift_f2as_policy, r->p[4] = (void *) sift_cc_policy_for_columns(r->p[0], r->p[1], r->i32[1], r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_kll,
	SiftColRel	ba = {.first = r->p[1]};
	sift_f2_kll_validate(r->p[2]);
	sift_f2_kll_columns(r->p[0], &ba, r->p[2], r->p[3]);
)
F2AS_CALL(sift_f2as_skip_decl, r->u32[0] = sift_skip_decl_take((const char **) r->p[0]);)
F2AS_CALL(sift_f2as_proj_columns, *(SiftProjColumns *) r->p[2] = sift_proj_columns_of_store(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_part_spec, sift_proj_part_spec(r->p[0], r->p[1], r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_row_dead, r->b[0] = sift_proj_sort_row_dead(r->p[0], r->p[1], r->u64[0]);)
F2AS_CALL(sift_f2as_read_open, r->p[2] = sift_proj_read_open(r->p[0], r->p[1], SIFT_PROJ_PART_ID);)
F2AS_CALL(sift_f2as_cursor_open, r->p[2] = sift_proj_cursor_on(r->p[0], r->p[1], false);)
F2AS_CALL(sift_f2as_cursor_next, r->b[0] = sift_proj_cursor_next(r->p[0], (const SiftRowBuf **) &r->p[1], &r->i32[1]);)
F2AS_CALL(sift_f2as_cursor_seek, r->b[0] = sift_proj_cursor_seek(r->p[0], r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_cursor_close, sift_proj_cursor_close(r->p[0]);)
F2AS_CALL(sift_f2as_seek_prepare, r->i32[2] = sift_agg_proj_seek_prepare(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3], (SiftKeyPred **) &r->p[4]);)
F2AS_CALL(sift_f2as_proj_choose, *(SiftAggProjChoice *) r->p[2] = sift_agg_proj_ctx_choose(r->p[0], r->p[1]);)
F2AS_CALL(sift_f2as_served_gens, r->p[2] = sift_agg_proj_served_gens(r->p[0], r->p[1], &r->i32[1]);)
F2AS_CALL(sift_f2as_derived_spec, r->b[0] = sift_derived_proj_spec(r->p[0], r->p[1], r->p[2], r->p[3], false);)
F2AS_CALL(sift_f2as_derived_ready,
	SiftColMetaPageData m = sift_col_meta_read(r->p[0]);
	r->b[0] = m.nderived_links != 0;
	if (r->b[0] || r->b[2]) {
		sift_derived_ledger_read(r->p[0], &m, r->p[2], r->b[1]);
		if (r->p[1] != NULL) {
			SiftDerivedLinkHeader id = sift_derived_identity(r->p[1], r->p[0]);
			SiftDerivedLedger *l = r->p[2];
			r->b[0] = l->header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&id, &l->header);
		}
	}
)
F2AS_CALL(sift_f2as_note_unusable, sift_derived_note_unusable(r->p[0], r->p[1], r->p[2], "sift_proj");)
F2AS_CALL(sift_f2as_quarantine_guard, r->b[0] = sift_derived_quarantine_guard(r->p[0], (void (*) (void *)) r->p[1], r->p[2], CurrentMemoryContext, r->p[3]);)
F2AS_CALL(sift_f2as_derived_base, *(SiftDerivedBase *) r->p[4] = sift_derived_base_of(r->p[0], r->p[1], r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_horizon_guard, (r->b[1] ? sift_horizon_read_unguard(r->p[0], r->b[0]) : (void) (r->b[0] = sift_horizon_read_guard(r->p[0])));)
F2AS_CALL(sift_f2as_refuse_candidate, sift_agg_arm_candidate_refused("sift_proj", r->p[0], AGG_REFUSE_PREDICATE, r->p[1], false);)
F2AS_CALL(sift_f2as_quarantine_planned, sift_quarantine_planned(r->p[0]);)
F2AS_CALL(sift_f2as_quarantined, r->b[0] = sift_index_quarantined(r->p[0]);)
F2AS_CALL(sift_f2as_explain, (ExplainPropertyText("Derived Index", r->p[0], r->p[1]), ExplainPropertyInteger("Projection Parts Used", NULL, r->i32[1], r->p[1]));)
F2AS_CALL(sift_f2as_advice, sift_stats_index_advice(r->u32[0], "sorted_projection_missing", r->i64[0], r->p[0]);)
F2AS_CALL(sift_f2as_prune, r->i32[1] = (int32) sift_store_granule_prune(r->p[0], r->u32[0], false, r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_answered, r->b[0] = sift_store_granule_answered(r->p[0], r->u32[0]);)

F2AS_CALL(sift_f2as_raise_error, ereport(ERROR, (errcode(r->i32[1]), errmsg("%s", (const char *) r->p[0]), r->p[1] ? errhint("%s", (const char *) r->p[1]) : 0));)
F2AS_CALL(sift_f2as_corrupt, SIFT_SEG_CORRUPT((Relation) r->p[0], r->u64[0], "%s", (const char *) r->p[1]);)
F2AS_CALL(sift_f2as_invariant, SIFT_INVARIANT(false, "%s", (const char *) r->p[0]);)
F2AS_CALL(sift_f2as_filter_action, r->b[0] = ((bool (*) (void *, const void *)) r->p[0])(r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_invoke, ((void (*) (void *)) r->p[0])(r->p[1]);)
F2AS_CALL(sift_f2as_recheck, r->b[0] = ((SiftAggRecheck) r->p[0])(r->p[1], r->u64[0]);)
F2AS_CALL(sift_f2as_vet, r->b[0] = ((SiftAggSortVetFn) r->p[0])(r->p[1], r->p[2], r->u64[0], r->b[1]);)
F2AS_CALL(sift_f2as_consume, ((void (*) (void *, const void *)) r->p[0])(r->p[1], r->p[2]);)
F2AS_CALL(sift_f2as_sink, r->b[0] = ((SiftF2PartSink) r->p[0])(r->p[1], r->p[2], r->b[1], r->p[3]);)
F2AS_CALL(sift_f2as_compare, r->b[0] = ((bool (*) (void *, const void *, const void *)) r->p[0])(r->p[1], r->p[2], r->p[3]);)
F2AS_CALL(sift_f2as_lookup, r->p[2] = (void *) ((const uint64 *(*) (void *, uint64, uint32)) r->p[0])(r->p[1], r->u64[0], r->u32[0]);)
F2AS_CALL(sift_f2as_unit, ((F2UnitFn) r->p[0])(r->p[1], r->p[2], &(F2Unit) {r->p[3], r->p[4], r->p[5], r->p[6], r->u64[0]}, r->p[7]);)
F2AS_CALL(sift_f2as_row, ((SiftAggRowFn) r->p[0])(r->p[1], r->u64[0], r->p[2]);)

SiftStatus sift_ile_jsonpath(uint64 arg0, uint64 arg1, JsonPathItem *arg2, JsonPathItem *arg3, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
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
SiftStatus sift_ile_json_value(JsonPathItem *arg0, uint64 arg1, Lit *arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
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

SiftStatus sift_ile_param(const Param *arg0, uint64 arg1, uint64 arg2, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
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

SiftStatus sift_ile_bytes(uint64 arg0, uint64 *out, SiftErrBuf *err) { SIFT_LEAF_TRY(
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
