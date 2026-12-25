/*
 * host_pg/f2_agg_pg_f2as_ext.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf dispatcher
 * for `r3_f2as_ffi` (AST, Expr, Tuplesort, Slot, Qual, Datum, StoreSchema, ProjAM).
 */
/* check-memory: allow-allocs follows statement quals/preds/dims */
#include "host_pg/f2_agg_pg.h"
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
#include "agg/cost/card_est.h"
#include "agg/plan/index_advice.h"
#include "agg/qual/bqual.h"
#include "agg/qual/qual.h"
#include "agg/qual/time_bounds.h"
#include "agg/refuse.h"
#include "agg/star/run.h"
#include "agg/stats.h"
#include "agg/text_qual.h"
#include "agg/vexpr/str.h"
#include "col/am/preds.h"
#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/agg/proj/plan_am.h"
#include "col/f2/agg/proj/seek.h"
#include "col/f2/agg/proj/sort_exec.h"
#include "col/f2/agg/proj/sort_ios.h"
#include "col/f2/agg/proj/sort_plan.h"
#include "col/f2/derived/proj.h"
#include "col/f2/key_sig.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/scan/ord_int.h"
#include "col/f2/scan/stream.h"
#include "col/f2/store/scan_int.h"
#include "col/f2/store/schema.h"
#include "col/f2/vacuum/run.h"
#include "col/skip/skip.h"
#include "core/compat.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/meta_peek.h"
#include "core/opclass.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/store/table_qual.h"
#include "table/f2/blob.h"

#pragma GCC diagnostic ignored "-Wmissing-prototypes"

typedef struct SiftF2AsPgReq
{
	void	   *p[12];
	uint64		u64[6];
	int64		i64[4];
	double		f64[4];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftF2AsPgReq;

typedef struct F2AsDpredCtx
{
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

/* ---- Secondary SIFT_HOST_TRY PG leaf dispatcher (AST/Expr/Sort/Datum/Store/Proj) ---- */
SiftStatus
sift_f2as_pg_ext_op(uint32 op, SiftF2AsPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			if (r->i32[0] == 0)
				r->p[0] = CreateTemplateTupleDesc(r->i32[1]);
			else if (r->i32[0] == 1)
				TupleDescInitEntry(r->p[0], (AttrNumber) r->i32[1], r->p[1], r->u32[0], r->i32[2], r->i32[3]);
			else if (r->i32[0] == 2)
				sift_tupdesc_finalize(r->p[0]);
			else if (r->i32[0] == 3)
				r->p[1] = MakeSingleTupleTableSlot(r->p[0], r->b[0] ? &TTSOpsMinimalTuple : &TTSOpsVirtual);
			else if (r->i32[0] == 4)
				ExecDropSingleTupleTableSlot(r->p[0]);
			else if (r->i32[0] == 5)
				(r->i32[1] == 0 ? ExecClearTuple(r->p[0]) : r->i32[1] == 1 ? (void) ExecStoreVirtualTuple(r->p[0]) : r->i32[1] == 2 ? (void) ExecStoreMinimalTuple(r->p[1], r->p[0], false) : r->i32[1] == 3 ? (void) ExecCopySlot(r->p[0], r->p[1]) : slot_getallattrs(r->p[0]));
			else if (r->i32[0] == 6)
				r->p[1] = ExecCopySlotMinimalTuple(r->p[0]);
			else if (r->i32[0] == 7)
				r->u64[0] = (uint64) slot_getattr(r->p[0], (AttrNumber) r->i32[1], &r->b[0]);
			else if (r->i32[0] == 8)
				r->p[3] = r->b[0] ? (void *) index_form_tuple(r->p[0], r->p[1], r->p[2]) : (void *) heap_form_tuple(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 9)
				heap_freetuple(r->p[0]);
			else if (r->i32[0] == 10)
			{
				TupleTableSlot *s = r->p[0];
				r->p[1] = s->tts_tupleDescriptor;
				r->p[2] = s->tts_values;
				r->p[3] = s->tts_isnull;
				r->i32[1] = s->tts_tupleDescriptor->natts;
			}
			else if (r->i32[0] == 11)
			{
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
			}
		}
		else if (op == 1)
		{
			if (r->i32[0] == 0)
				r->p[5] = tuplesort_begin_heap(r->p[0], r->i32[1], r->p[1], r->p[2], r->p[3], r->p[4], r->i32[2], NULL, TUPLESORT_RANDOMACCESS);
			else if (r->i32[0] == 1)
				tuplesort_puttupleslot(r->p[0], r->p[1]);
			else if (r->i32[0] == 2)
				r->b[1] = tuplesort_gettupleslot(r->p[0], r->b[0], false, r->p[1], NULL);
			else if (r->i32[0] == 3)
				(r->i32[1] == 0 ? tuplesort_performsort : r->i32[1] == 1 ? tuplesort_rescan : r->i32[1] == 2 ? tuplesort_markpos : r->i32[1] == 3 ? tuplesort_restorepos : tuplesort_end)(r->p[0]);
		}
		else if (op == 2)
		{
			if (r->i32[0] == 0)
			{
				IndexScanDesc sc = RelationGetIndexScan(r->p[0], r->i32[1], r->i32[2]);
				sift_quarantine_net(r->p[0], sift_meta_peek_format(r->p[0]).flags);
				SIFT_COL_OPEN_GATE();
				r->p[1] = sc;
			}
			else if (r->i32[0] == 1)
				r->b[0] = sift_col_ioss_take(r->p[0], &r->b[1], &r->b[2], r->p[1]);
			else if (r->i32[0] == 2)
			{
				Snapshot	sn = r->p[0];
				r->b[0] = sn && IsMVCCSnapshot(sn);
				r->u32[0] = sn ? sn->curcid : 0;
				r->u32[1] = GetCurrentCommandId(false);
				r->b[1] = IsolationIsSerializable();
				r->b[2] = ActiveSnapshotSet();
				r->p[1] = r->b[2] ? GetActiveSnapshot() : GetTransactionSnapshot();
				r->b[3] = r->p[1] && r->p[2] && r->b[1] && CheckForSerializableConflictOutNeeded(r->p[2], r->p[0]);
			}
			else if (r->i32[0] == 3)
				CHECK_FOR_INTERRUPTS();
			else if (r->i32[0] == 4)
				r->u32[1] = visibilitymap_get_status(r->p[0], r->u32[0], r->p[1]);
			else if (r->i32[0] == 6)
				sift_stat_add((SiftStat) r->i32[1], r->i64[0]);
			else if (r->i32[0] == 7)
			{
				if (r->i32[1] == 0)
					F2_STAT_ADD(zone_skipped, r->u64[0]);
				else if (r->i32[1] == 1)
					F2_STAT_ADD(strides_pruned, r->u64[0]);
				else if (r->i32[1] == 2)
					F2_STAT(partitions_time_skipped);
				else
					F2_STAT_ADD(parts_time_skipped, r->u64[0]);
			}
			else if (r->i32[0] == 8)
				SIFT_F2_GATE(SIFT_F2_GATE_PROJ_SCAN_REST);
			else if (r->i32[0] == 9)
			{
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
			}
			else if (r->i32[0] == 10)
				r->f64[0] = cpu_index_tuple_cost;
		}
		else if (op == 3)
		{
			if (r->i32[0] == 0)
				sift_f2_scan_count(r->p[0]);
			else if (r->i32[0] == 1)
				sift_f2_scan_collect(r->p[0], r->p[1]);
			else if (r->i32[0] == 2)
				sift_f2_scan_emit_tid(r->p[0], r->p[1], r->u64[0]);
			else if (r->i32[0] == 3)
				r->i32[2] = sift_f2_scan_append_ext(r->p[0], r->i32[1]);
			else if (r->i32[0] == 4)
				r->p[2] = (void *) sift_f2_scan_plan_get(r->p[0], r->p[1]);
			else if (r->i32[0] == 5)
				r->i32[1] = r->b[0] ? sift_f2_first_reaching(r->p[0], r->p[1]) : sift_f2_last_overlapping(r->p[0], r->i32[2], r->p[1]);
			else if (r->i32[0] == 6)
				r->b[0] = sift_f2_select_entry(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4]);
			else if (r->i32[0] == 7)
				r->b[0] = sift_f2_entry_meets_time(r->p[0], r->p[1]);
			else if (r->i32[0] == 8)
				r->b[0] = sift_f2_part_meets_time(r->p[0], r->p[1]);
			else if (r->i32[0] == 9)
				r->b[0] = sift_f2_part_overlaps(r->p[0], r->p[1]);
			else if (r->i32[0] == 10)
				r->b[0] = sift_f2_part_wanted(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 11)
				r->b[0] = sift_f2_slab_wanted(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 12)
				r->b[0] = sift_f2_l0_bounds_wanted(r->p[0], r->p[1], r->p[2], sift_f2_spec_key_sig(r->p[3]));
			else if (r->i32[0] == 13)
				r->b[0] = sift_f2_key_set(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3]);
			else if (r->i32[0] == 14)
				sift_f2_key_set_union(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 15)
				r->b[0] = sift_f2_time_window(r->p[0], r->p[1], r->i32[1], r->p[2]);
			else if (r->i32[0] == 16)
				sift_f2_key_plan(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3], r->p[4]);
			else if (r->i32[0] == 17)
				r->b[0] = sift_f2_rel_key_spec(r->p[0], r->p[1]);
			else if (r->i32[0] == 18)
				sift_key_plan_row_bound(r->p[0], r->p[1], (SiftKeyOp) r->u32[0], r->p[2], r->i32[1]);
			else if (r->i32[0] == 19)
				sift_key_plan_build(r->p[0], r->p[1], r->i32[1], r->p[2]);
			else if (r->i32[0] == 20)
				r->b[0] = sift_f2_native_order_matches(r->p[0]);
			else if (r->i32[0] == 21)
				sift_f2_stream_drain(r->p[0], (void (*) (F2Scan *, uint64)) r->p[1]);
			else if (r->i32[0] == 22)
				compile_preds(r->p[0], r->p[1]);
			else if (r->i32[0] == 23)
				scan_slab(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->u32[0], r->p[5], r->p[6]);
			else if (r->i32[0] == 24)
				scan_span(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->u32[0], r->u32[1], r->p[5], r->p[6]);
			else if (r->i32[0] == 25)
				r->b[0] = part_open_slot(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->u64[0], r->p[6], r->p[7], PG_UINT32_MAX, r->p[8]);
			else if (r->i32[0] == 26)
				sift_f2_maint_note_parts(r->p[0], r->p[1], r->i32[1], r->b[0]);
			else if (r->i32[0] == 27)
			{
#ifdef SIFT_TESTING
				sift_col_test_inval(r->p[0]);
#endif
			}
			else if (r->i32[0] == 28)
				r->b[0] = scan_preds(r->p[0], r->p[1], r->p[2]);
		}
		else if (op == 4)
		{
			if (r->i32[0] == 0)
				r->u64[0] = (uint64) sift_col_values_datum(r->p[0], r->u32[0], (int16) r->i32[1], r->b[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 1)
				r->u64[0] = (uint64) sift_f2_view_numeric_exception(r->p[0], r->i32[1]);
			else if (r->i32[0] == 2)
				r->u64[0] = (uint64) sift_col_key_numeric(r->i32[1], r->i64[0]);
			else if (r->i32[0] == 3)
				r->b[0] = sift_col_numeric_leaf_key(r->i32[1], (Datum) r->u64[0], &r->i64[0]);
			else if (r->i32[0] == 4)
			{
				r->b[0] = sift_col_numeric_key_fits(r->i32[1], (Datum) r->u64[0]);
				if (r->b[0])
				{
					r->i64[0] = sift_col_numeric_key(r->i32[1], (Datum) r->u64[0], SIFT_COL_ROUND_DOWN);
					r->i64[1] = sift_col_numeric_key(r->i32[1], (Datum) r->u64[0], SIFT_COL_ROUND_UP);
				}
			}
			else if (r->i32[0] == 5)
				r->u64[0] = (uint64) sift_f2_bare_datum_of(r->u32[0], r->p[0], r->u32[1], r->p[1]);
			else if (r->i32[0] == 6)
			{
				JsonbValue	v = {.type = jbvNull};
				if (r->b[0])
				{
					SiftStrView sv = sift_f2_agg_text_view(r->p[0], r->i32[1], false);
					v = (JsonbValue) {.type = jbvString, .val.string = {.len = sv.len, .val = (char *) sift_vstr_bytes(&sv)}};
				}
				r->u64[0] = (uint64) JsonbPGetDatum(JsonbValueToJsonb(&v));
			}
			else if (r->i32[0] == 7)
				r->u64[0] = (uint64) PointerGetDatum(cstring_to_text_with_len(r->p[0], r->i32[1]));
			else if (r->i32[0] == 8)
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) r->u64[0]));
				r->p[0] = VARDATA_ANY(t);
				r->u32[0] = (uint32) VARSIZE_ANY_EXHDR(t);
				r->u32[1] = (uint32) VARSIZE_ANY(t);
			}
			else if (r->i32[0] == 9)
				r->u64[1] = (uint64) datumCopy((Datum) r->u64[0], r->b[0], (int16) r->i32[1]);
			else if (r->i32[0] == 10)
				r->u64[1] = (uint64) fetch_att(r->p[0], true, r->i32[1]);
			else if (r->i32[0] == 11)
				r->u64[0] = (uint64) sift_derived_scalar_datum(r->p[0], r->p[1], r->i32[1], *(const SiftCell *) r->p[2], r->p[3]);
			else if (r->i32[0] == 12)
			{
				ArrayType  *a = DatumGetArrayTypeP((Datum) r->u64[0]);
				r->u32[0] = ARR_ELEMTYPE(a);
				r->i32[1] = ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a));
				if (r->b[0])
					sift_store_deconstruct_array(a, r->u32[1], r->p[0], r->p[1], &r->i32[2]);
			}
			else if (r->i32[0] == 13)
				r->p[1] = construct_array(r->p[0], r->i32[1], r->u32[0], (int) r->i32[2], r->b[0], (char) r->i32[3]);
			else if (r->i32[0] == 14)
				key_value(r->u32[0], -1, (Datum) r->u64[0], r->p[0]);
			else if (r->i32[0] == 15)
				r->u64[0] = (uint64) NumericGetDatum(DatumGetNumeric((Datum) r->u64[0]));
		}
		else if (op == 5)
		{
			if (r->i32[0] == 0)
				r->u32[1] = r->i32[1] == 0 ? getBaseType(r->u32[0]) : r->i32[1] == 1 ? exprType(r->p[0]) : r->i32[1] == 2 ? get_commutator(r->u32[0]) : r->i32[1] == 3 ? get_negator(r->u32[0]) : r->i32[1] == 4 ? get_opcode(r->u32[0]) : r->i32[1] == 5 ? get_opclass_family(r->u32[0]) : r->i32[1] == 6 ? get_opclass_input_type(r->u32[0]) : r->i32[1] == 7 ? GetDefaultOpClass(r->u32[0], BTREE_AM_OID) : r->i32[1] == 8 ? sift_default_btree_opclass(r->u32[0]) : r->i32[1] == 9 ? sift_default_btree_opfamily(r->u32[0]) : get_array_type(r->u32[0]);
			else if (r->i32[0] == 1)
				r->i32[1] = get_op_opfamily_strategy(r->u32[0], r->u32[1]);
			else if (r->i32[0] == 2)
				get_op_opfamily_properties(r->u32[0], r->u32[1], false, &r->i32[1], &r->u32[2], &r->u32[3]);
			else if (r->i32[0] == 3)
				r->u32[3] = get_opfamily_member(r->u32[0], r->u32[1], r->u32[2], (int16) r->i32[1]);
			else if (r->i32[0] == 4)
			{
				TypeCacheEntry *t = lookup_type_cache(r->u32[0], TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR);
				r->u32[1] = t->btree_opf;
				r->u32[2] = t->btree_opintype;
				r->u32[3] = t->eq_opr;
			}
			else if (r->i32[0] == 5)
			{
				int16		el;
				char		ea;
				get_typlenbyvalalign(r->u32[0], &el, &r->b[0], &ea);
				r->i32[1] = el;
				r->i32[2] = (int32) ea;
			}
			else if (r->i32[0] == 6)
				r->i32[1] = sift_agg_qual_private_strategy(r->u32[0], r->u32[1]);
			else if (r->i32[0] == 7)
				r->b[0] = r->b[1] ? sift_text_bytes_equal(r->u32[0]) : sift_int_pair(r->u32[0], r->u32[1]);
			else if (r->i32[0] == 8)
				get_atttypetypmodcoll(r->u32[0], (AttrNumber) r->i32[1], &r->u32[1], &r->i32[2], &r->u32[2]);
			else if (r->i32[0] == 9)
				r->i32[1] = get_attnum(r->u32[0], r->p[0]);
			else if (r->i32[0] == 10)
				r->p[1] = r->i32[1] == 0 ? (void *) get_rel_name(r->u32[0]) : r->i32[1] == 1 ? (void *) get_attname(r->u32[0], (AttrNumber) r->i32[2], false) : r->i32[1] == 2 ? (void *) quote_identifier(r->p[0]) : r->i32[1] == 3 ? (void *) quote_qualified_identifier(get_namespace_name(get_rel_namespace(r->u32[0])), get_rel_name(r->u32[0])) : (void *) quote_literal_cstr(r->p[0]);
			else if (r->i32[0] == 11)
				r->u32[1] = (uint32) sift_col_type_of_oid(r->u32[0]);
		}
		else if (op == 6)
		{
			const Node *n = r->p[0];
			if (r->i32[0] == 0 && n != NULL)
			{
				r->i32[1] = IsA(n, OpExpr) ? 1 : IsA(n, FuncExpr) ? 2 : IsA(n, Var) ? 3 : IsA(n, Const) ? 4 : is_orclause(n) ? 5 : is_andclause(n) ? 6 : IsA(n, NullTest) ? 7 : IsA(n, ScalarArrayOpExpr) ? 8 : IsA(n, CaseExpr) ? 9 : IsA(n, CoerceViaIO) ? 10 : IsA(n, CustomPath) ? 11 : 0;
				if (r->i32[1] == 1)
					(r->u32[0] = ((const OpExpr *) n)->opno, r->u32[1] = ((const OpExpr *) n)->inputcollid, r->p[1] = ((const OpExpr *) n)->args);
				else if (r->i32[1] == 2)
					(r->u32[0] = ((const FuncExpr *) n)->funcid, r->u32[1] = ((const FuncExpr *) n)->funcresulttype, r->p[1] = ((const FuncExpr *) n)->args);
				else if (r->i32[1] == 3)
				{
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
				else if (r->i32[1] == 9)
				{
					const CaseExpr *ce = (const CaseExpr *) n;
					r->p[1] = ce->arg;
					r->p[2] = ce->args;
					r->p[3] = ce->defresult;
					if (list_length(ce->args) == 1)
					{
						const CaseWhen *cw = linitial_node(CaseWhen, ce->args);
						r->p[4] = cw->expr;
						r->p[5] = cw->result;
					}
				}
				else if (r->i32[1] == 10)
					(r->u32[0] = ((const CoerceViaIO *) n)->resulttype, r->p[1] = ((const CoerceViaIO *) n)->arg);
				else if (r->i32[1] == 11)
					r->p[1] = (void *) ((const CustomPath *) n)->methods;
			}
			else if (r->i32[0] == 1)
			{
				const RelOptInfo *rel = r->p[0];
				r->p[1] = rel->indexlist;
				r->p[2] = rel->pathlist;
				r->p[3] = rel->baserestrictinfo;
				r->u32[0] = rel->relid;
				r->f64[0] = rel->rows;
			}
			else if (r->i32[0] == 2)
			{
				const IndexOptInfo *ix = r->p[0];
				r->u32[0] = ix->indexoid;
				r->u32[1] = ix->relam;
				r->b[0] = ix->hypothetical;
				r->b[1] = ix->indpred == NIL || ix->predOK;
				r->b[2] = ix->indpred == NIL;
				r->i32[1] = ix->ncolumns;
				r->p[1] = ix->indexkeys;
			}
			else if (r->i32[0] == 3)
			{
				const PlannerInfo *rt = r->p[0];
				r->p[1] = rt->query_pathkeys;
				r->p[2] = rt->parse->limitCount;
				r->p[3] = rt->parse->limitOffset;
			}
			else if (r->i32[0] == 4)
			{
				const PathKey *pk = r->p[0];
				r->p[1] = pk->pk_eclass->ec_members;
				r->u32[0] = pk->pk_eclass->ec_collation;
				r->u32[1] = pk->pk_opfamily;
				r->b[0] = sift_pathkey_descending(pk);
				r->b[1] = pk->pk_nulls_first;
				r->p[2] = list_length(pk->pk_eclass->ec_members) > 0 ? ((const EquivalenceMember *) linitial(pk->pk_eclass->ec_members))->em_expr : NULL;
			}
			else if (r->i32[0] == 5)
				r->p[1] = ((const RestrictInfo *) r->p[0])->clause;
			else if (r->i32[0] == 6)
				r->p[1] = (void *) strVal(r->p[0]);
			else if (r->i32[0] == 7)
				(r->p[1] = ((const Query *) r->p[0])->limitCount, r->p[2] = ((const Query *) r->p[0])->limitOffset);
		}
		else if (op == 7)
		{
			if (r->i32[0] == 0)
				r->p[1] = makeVar(1, (AttrNumber) r->i32[1], r->u32[0], r->i32[2], r->u32[1], 0);
			else if (r->i32[0] == 1)
				r->p[1] = makeNode(NullTest), ((NullTest *) r->p[1])->arg = r->p[0], ((NullTest *) r->p[1])->nulltesttype = r->b[0] ? IS_NULL : IS_NOT_NULL, ((NullTest *) r->p[1])->location = -1;
			else if (r->i32[0] == 2)
				r->p[1] = makeRelabelType(r->p[0], r->u32[0], -1, r->u32[1], COERCE_IMPLICIT_CAST);
			else if (r->i32[0] == 3)
				r->p[1] = makeConst(r->u32[0], -1, r->u32[1], r->i32[1], (Datum) r->u64[0], false, r->b[0]);
			else if (r->i32[0] == 4)
				r->p[2] = make_opclause(r->u32[0], BOOLOID, false, r->p[0], r->p[1], InvalidOid, r->u32[1]);
			else if (r->i32[0] == 5)
				r->p[1] = makeBoolExpr(NOT_EXPR, list_make1(r->p[0]), -1);
			else if (r->i32[0] == 6)
			{
				ScalarArrayOpExpr *sa = makeNode(ScalarArrayOpExpr);
				*sa = (ScalarArrayOpExpr) {.xpr.type = T_ScalarArrayOpExpr, .opno = r->u32[0], .opfuncid = get_opcode(r->u32[0]), .useOr = r->b[0], .inputcollid = r->u32[1], .args = list_make2(r->p[0], r->p[1]), .location = -1};
				r->p[2] = sa;
			}
			else if (r->i32[0] == 7)
				r->b[0] = predicate_implied_by(list_make1(r->p[0]), r->p[1], false);
			else if (r->i32[0] == 8)
				r->b[0] = !contain_var_clause(r->p[0]) && !contain_volatile_functions(r->p[0]) && !contain_subplans(r->p[0]);
			else if (r->i32[0] == 9)
				r->p[2] = estimate_expression_value(r->p[0], r->p[1]);
			else if (r->i32[0] == 10)
				pull_varattnos(r->p[0], 1, r->p[1]);
			else if (r->i32[0] == 11)
				r->p[1] = f2as_dpred_mut(r->p[0], &(F2AsDpredCtx) {(AttrNumber) r->i32[1], r->u32[0], r->u32[1], r->i32[2]});
			else if (r->i32[0] == 12)
				r->p[1] = ExecInitExpr(r->p[0], NULL);
			else if (r->i32[0] == 13)
				r->u64[0] = (uint64) (r->b[1] ? ExecEvalExprSwitchContext(r->p[0], r->p[1], &r->b[0]) : ExecEvalExpr(r->p[0], r->p[1], &r->b[0]));
			else if (r->i32[0] == 14)
			{
				ExprContext *ec = CreateStandaloneExprContext();
				ParamListInfo pli = makeParamList(1);
				pli->params[0] = (ParamExternData) {.value = (Datum) 0, .isnull = true, .pflags = PARAM_FLAG_CONST, .ptype = r->u32[0]};
				ec->ecxt_param_list_info = pli;
				r->p[0] = ec;
				r->p[1] = pli;
			}
			else if (r->i32[0] == 15)
				(r->b[0] ? FreeExprContext((ExprContext *) r->p[0], true) : ResetExprContext((ExprContext *) r->p[0]));
			else if (r->i32[0] == 16)
			{
				ParamListInfo pli = r->p[0];
				pli->params[0].isnull = r->b[0];
				pli->params[0].value = (Datum) r->u64[0];
			}
		}
		else if (op == 8)
		{
			if (r->i32[0] == 0)
			{
				SiftColWTest t;
				const SiftColPred *alt[2];
				int			n[2];
				sift_col_shape_test(r->p[0], r->u32[0], r->i32[1], (Datum) r->u64[0], CurrentMemoryContext, &t);
				r->i32[2] = sift_colw_alts(&t, alt, n);
				r->p[1] = (void *) alt[0];
				r->i32[3] = n[0];
			}
			else if (r->i32[0] == 1)
			{
				SiftCardZone z = sift_card_zone(r->p[0], r->i32[1], r->u32[0]), h = sift_card_zone(r->p[0], r->i32[2], r->u32[0]);
				SiftZone	zn = {.min = z.min, .max = z.max, .nnull = z.nnull};
				r->b[0] = z.nnull <= h.nnull && sift_f2_zone_verdict(r->p[1], r->p[2], &zn, ((const SiftCardStatsView *) r->p[0])->sample[r->u32[0]].nrows, false, NULL) == Z_NONE;
			}
			else if (r->i32[0] == 2)
				r->p[0] = (void *) sift_f2_agg_card_view(r->u32[0], r->b[0]);
			else if (r->i32[0] == 3)
				sift_agg_input_init_rel(r->p[0], r->p[1]);
			else if (r->i32[0] == 4)
				r->b[0] = sift_agg_time_bound_of(r->p[0], SIFT_AGG_BQ_RELID, r->p[1], r->p[2]);
			else if (r->i32[0] == 5)
				r->b[0] = sift_f2_agg_eval_const_or_runtime(r->p[0], r->p[1], (Datum *) &r->u64[0], &r->b[1]);
			else if (r->i32[0] == 6)
				r->b[0] = sift_agg_json_member(r->p[0], r->b[1], (const Var **) &r->p[1], (const char **) &r->p[2]);
			else if (r->i32[0] == 7)
			{
				SiftAggCol	col = sift_agg_member_col(r->p[0], (AttrNumber) r->i32[1]);
				r->i32[2] = col.attno;
				r->u32[0] = col.typid;
				r->b[0] = col.jsonb_cast;
				r->p[1] = sift_agg_member_path(r->p[0], col.jmember);
			}
			else if (r->i32[0] == 8)
				sift_agg_json_append_scankeys(r->p[0], r->u32[0], true, r->p[1], &r->i32[1]);
			else if (r->i32[0] == 9)
			{
				ColKeys    *ck = r->p[2];
				r->b[0] = sift_col_key_preds(r->p[0], r->i32[1], ck, r->p[1]);
				r->b[1] = ck->recheck;
				r->i32[2] = r->b[0] ? sift_f2_net_lane_preds(ck->defs, r->p[1], sift_col_preds_keep(r->p[1], r->i32[1])) : 0;
			}
			else if (r->i32[0] == 10)
				r->p[1] = (void *) sift_col_or_consts(r->p[0], &r->u32[0], (Datum **) &r->p[2], &r->i32[1]);
			else if (r->i32[0] == 11)
			{
				uint32		dr = r->u32[0];
				(r->i32[1] == 0 ? sift_star_gather_str(r->p[0], r->i32[2], &dr, 1, r->p[1], r->p[2]) : r->i32[1] == 1 ? sift_star_gather_datum(r->p[0], r->i32[2], &dr, 1, r->p[1], r->p[2]) : sift_star_gather_bits(r->p[0], r->i32[2], &dr, 1, r->p[1], r->p[2]));
			}
		}
		else if (op == 9)
		{
			if (r->i32[0] == 0)
				r->p[2] = sift_scope_parse(r->p[0], (const char **) &r->p[1]);
			else if (r->i32[0] == 1)
				r->p[2] = sift_cschema_create(r->p[0], r->p[1], r->i32[1]);
			else if (r->i32[0] == 2)
				r->p[4] = (void *) sift_cc_policy_for_columns(r->p[0], r->p[1], r->i32[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 3)
			{
				SiftColRel	ba = {.first = r->p[1]};
				sift_f2_kll_validate(r->p[2]);
				sift_f2_kll_columns(r->p[0], &ba, r->p[2], r->p[3]);
			}
			else if (r->i32[0] == 4)
				r->u32[0] = sift_skip_decl_take((const char **) r->p[0]);
			else if (r->i32[0] == 5)
				*(SiftProjColumns *) r->p[2] = sift_proj_columns_of_store(r->p[0], r->p[1]);
			else if (r->i32[0] == 6)
				sift_proj_part_spec(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 7)
				r->b[0] = sift_proj_sort_row_dead(r->p[0], r->p[1], r->u64[0]);
			else if (r->i32[0] == 8)
				r->p[2] = sift_proj_read_open(r->p[0], r->p[1], SIFT_PROJ_PART_ID);
			else if (r->i32[0] == 9)
				r->p[2] = sift_proj_cursor_on(r->p[0], r->p[1], false);
			else if (r->i32[0] == 10)
				r->b[0] = sift_proj_cursor_next(r->p[0], (const SiftRowBuf **) &r->p[1], &r->i32[1]);
			else if (r->i32[0] == 11)
				r->b[0] = sift_proj_cursor_seek(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 12)
				sift_proj_cursor_close(r->p[0]);
			else if (r->i32[0] == 13)
				r->i32[2] = sift_agg_proj_seek_prepare(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3], (SiftKeyPred **) &r->p[4]);
			else if (r->i32[0] == 14)
				*(SiftAggProjChoice *) r->p[2] = sift_agg_proj_ctx_choose(r->p[0], r->p[1]);
			else if (r->i32[0] == 15)
				r->p[2] = sift_agg_proj_served_gens(r->p[0], r->p[1], &r->i32[1]);
			else if (r->i32[0] == 16)
				r->b[0] = sift_derived_proj_spec(r->p[0], r->p[1], r->p[2], r->p[3], false);
			else if (r->i32[0] == 17)
			{
				SiftColMetaPageData m = sift_col_meta_read(r->p[0]);
				r->b[0] = m.nderived_links != 0;
				if (r->b[0] || r->b[2])
				{
					sift_derived_ledger_read(r->p[0], &m, r->p[2], r->b[1]);
					if (r->p[1] != NULL)
					{
						SiftDerivedLinkHeader id = sift_derived_identity(r->p[1], r->p[0]);
						SiftDerivedLedger *l = r->p[2];
						r->b[0] = l->header.derived_state == SIFT_DERIVED_READY && sift_derived_same_base(&id, &l->header);
					}
				}
			}
			else if (r->i32[0] == 18)
				sift_derived_note_unusable(r->p[0], r->p[1], r->p[2], "sift_proj");
			else if (r->i32[0] == 19)
				r->b[0] = sift_derived_quarantine_guard(r->p[0], (void (*) (void *)) r->p[1], r->p[2], CurrentMemoryContext, r->p[3]);
			else if (r->i32[0] == 20)
				*(SiftDerivedBase *) r->p[4] = sift_derived_base_of(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 21)
				(r->b[1] ? sift_horizon_read_unguard(r->p[0], r->b[0]) : (void) (r->b[0] = sift_horizon_read_guard(r->p[0])));
			else if (r->i32[0] == 22)
				sift_agg_arm_candidate_refused("sift_proj", r->p[0], AGG_REFUSE_PREDICATE, r->p[1], false);
			else if (r->i32[0] == 23)
				sift_quarantine_planned(r->p[0]);
			else if (r->i32[0] == 24)
				r->b[0] = sift_index_quarantined(r->p[0]);
			else if (r->i32[0] == 25)
				(ExplainPropertyText("Derived Index", r->p[0], r->p[1]), ExplainPropertyInteger("Projection Parts Used", NULL, r->i32[1], r->p[1]));
			else if (r->i32[0] == 26)
				sift_stats_index_advice(r->u32[0], "sorted_projection_missing", r->i64[0], r->p[0]);
			else if (r->i32[0] == 27)
				r->i32[1] = (int32) sift_store_granule_prune(r->p[0], r->u32[0], false, r->p[1], r->p[2]);
			else if (r->i32[0] == 28)
				r->b[0] = sift_store_granule_answered(r->p[0], r->u32[0]);
		}
		else if (op == 10)
		{
			if (r->i32[0] == 0)
				ereport(ERROR, (errcode(r->i32[1]), errmsg("%s", (const char *) r->p[0]), r->p[1] ? errhint("%s", (const char *) r->p[1]) : 0));
			else if (r->i32[0] == 1)
				SIFT_SEG_CORRUPT((Relation) r->p[0], r->u64[0], "%s", (const char *) r->p[1]);
			else if (r->i32[0] == 2)
				SIFT_INVARIANT(false, "%s", (const char *) r->p[0]);
			else if (r->i32[0] == 3)
				r->b[0] = ((bool (*) (void *, const void *)) r->p[0])(r->p[1], r->p[2]);
			else if (r->i32[0] == 4)
				((void (*) (void *)) r->p[0])(r->p[1]);
			else if (r->i32[0] == 5)
				r->b[0] = ((SiftAggRecheck) r->p[0])(r->p[1], r->u64[0]);
			else if (r->i32[0] == 6)
				r->b[0] = ((SiftAggSortVetFn) r->p[0])(r->p[1], r->p[2], r->u64[0], r->b[1]);
			else if (r->i32[0] == 7)
				((void (*) (void *, const void *)) r->p[0])(r->p[1], r->p[2]);
			else if (r->i32[0] == 8)
				r->b[0] = ((SiftF2PartSink) r->p[0])(r->p[1], r->p[2], r->b[1], r->p[3]);
			else if (r->i32[0] == 9)
				r->b[0] = ((bool (*) (void *, const void *, const void *)) r->p[0])(r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 10)
				r->p[2] = (void *) ((const uint64 *(*) (void *, uint64, uint32)) r->p[0])(r->p[1], r->u64[0], r->u32[0]);
			else if (r->i32[0] == 11)
				((F2UnitFn) r->p[0])(r->p[1], r->p[2], &(F2Unit) {r->p[3], r->p[4], r->p[5], r->p[6], r->u64[0]}, r->p[7]);
			else if (r->i32[0] == 12)
				((SiftAggRowFn) r->p[0])(r->p[1], r->u64[0], r->p[2]);
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
