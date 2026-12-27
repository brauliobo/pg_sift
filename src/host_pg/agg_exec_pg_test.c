/*
 * host_pg/agg_exec_pg_test.c - SIFT_TESTING-only PG_FUNCTION_INFO_V1 SQL test
 * trampolines, radix test worker, admission checkpoint, and PG test leaf ops.
 */
/* check-memory: allow-allocs test-only SQL fixture */
#include "postgres.h"

#ifdef SIFT_TESTING
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/parallel.h"
#include "access/table.h"
#include "catalog/namespace.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "parser/analyze.h"
#include "rewrite/rewriteHandler.h"
#include "storage/lmgr.h"
#include "tcop/tcopprot.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"
#include "agg/cost/ffi.h"
#include "agg/distinct/ffi.h"
#include "agg/ffi.h"
#include "agg/group/ffi.h"
#include "agg/ht/ffi.h"
#include "agg/join/ffi.h"
#include "agg/par/ffi.h"
#include "agg/par/par.h"
#include "agg/engine.h"
#include "agg/topn/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "agg/win/ffi.h"
#include "core/runtime.h"
#include "core/compat.h"
#include "core/ffi.h"
#include "core/cachebudget.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#include "host_pg/ffi_pg.h"

#include "host_pg/agg_exec_pg_group.h"

SiftDuStats sift_du_stats;

extern SiftStatus sift_rs_test_sql_dispatch(uint32 id, void *fcinfo, uint64 *res_out, bool *is_null_out,
											SiftErrBuf *err);
extern SiftStatus sift_rs_radix_test_worker(void *seg, void *toc, SiftErrBuf *err);
extern void sift_rs_bridge_upper_hook(void *root, int stage, void *input_rel, void *output_rel, void *extra);
extern void sift_rs_bridge_rel_hook(void *root, void *rel, uint32 rti, void *rte);
extern void sift_rs_lat_memo_take_stats(bool reset, int64 *out);

static create_upper_paths_hook_type prev_test_upper_hook;
static set_rel_pathlist_hook_type prev_test_rel_hook;

static void
bridge_upper_tramp(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel,
				   void *extra)
{
	if (prev_test_upper_hook != NULL)
		prev_test_upper_hook(root, stage, input_rel, output_rel, extra);
	sift_rs_bridge_upper_hook(root, (int)stage, input_rel, output_rel, extra);
}

static void
bridge_rel_tramp(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_test_rel_hook != NULL)
		prev_test_rel_hook(root, rel, rti, rte);
	sift_rs_bridge_rel_hook(root, rel, (uint32)rti, rte);
}

extern SiftStatus sift_check_store(uint64 oid, bool table, const SiftStoreOps **result, SiftErrBuf *err);
SiftStatus
sift_check_store(uint64 oid, bool table, const SiftStoreOps **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		LockRelationOid(oid, AccessShareLock);
		*result = sift_store_ops_for_oid(oid, table);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_input(uint64 oid, bool table, SiftAggInput *input, SiftErrBuf *err);
SiftStatus
sift_check_input(uint64 oid, bool table, SiftAggInput *input, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Relation rel = table ? table_open(oid, AccessShareLock) : index_open(oid, AccessShareLock);
		if (table)
			sift_agg_input_init_table(input, rel);
		else
			sift_agg_input_init_rel(input, rel);
		relation_close(rel, NoLock);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_estate(EState **result, MemoryContext *old, SiftErrBuf *err);
SiftStatus
sift_check_estate(EState **result, MemoryContext *old, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		EState *es = CreateExecutorState();
		es->es_snapshot = GetActiveSnapshot();
		*result = es;
		*old = MemoryContextSwitchTo(es->es_query_cxt);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_close(EState *es, MemoryContext old, SiftErrBuf *err);
SiftStatus
sift_check_close(EState *es, MemoryContext old, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		MemoryContextSwitchTo(old);
		FreeExecutorState(es);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_qual(uint64 oid, int64 value, int att, SiftAggInput *input, SiftAggVexpr *expr,
								  bool *result, SiftErrBuf *err);
SiftStatus
sift_check_qual(uint64 oid, int64 value, int att, SiftAggInput *input, SiftAggVexpr *expr, bool *result,
				SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const Oid typid = (Oid)oid;
		Datum d = typid == INT2OID	 ? Int16GetDatum((int16)value)
				  : typid == INT4OID ? Int32GetDatum((int32)value)
									 : Int64GetDatum(value);
		OpExpr *opx =
			(OpExpr *)make_opclause(OpernameGetOprid(list_make1(makeString(">")), typid, typid), BOOLOID,
									false, (Expr *)makeVar(1, att, typid, -1, InvalidOid, 0),
									(Expr *)makeConst(typid, -1, InvalidOid,
													  typid == INT2OID	 ? 2
													  : typid == INT4OID ? 4
																		 : 8,
													  d, false, true),
									InvalidOid, InvalidOid);
		set_opfuncid(opx);
		*result = sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(opx), 1, NULL, (SiftAggInput *)input,
									   (SiftAggVexpr *)expr);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_bind(SiftAggInput *input, EState *es, SiftErrBuf *err);
SiftStatus
sift_check_bind(SiftAggInput *input, EState *es, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_agg_input_bind(input, es);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_connect(SiftErrBuf *err);
SiftStatus
sift_check_connect(SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SPI_connect();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_disconnect(SiftErrBuf *err);
SiftStatus
sift_check_disconnect(SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		SPI_finish();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_hooks(bool remove, SiftErrBuf *err);
SiftStatus
sift_check_hooks(bool remove, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		sift_test_bridge_init();
		prev_test_upper_hook = create_upper_paths_hook;
		prev_test_rel_hook = set_rel_pathlist_hook;
		create_upper_paths_hook = bridge_upper_tramp;
		set_rel_pathlist_hook = bridge_rel_tramp;
		if (remove)
			sift_store_ops_unregister(&sift_test_bridge_ops);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_restore(SiftErrBuf *err);
SiftStatus
sift_check_restore(SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		create_upper_paths_hook = prev_test_upper_hook;
		set_rel_pathlist_hook = prev_test_rel_hook;
		sift_store_ops_register(&sift_test_bridge_ops);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_execute(const char *sql, uint64 *rows, int *cols, SiftErrBuf *err);
SiftStatus
sift_check_execute(const char *sql, uint64 *rows, int *cols, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (SPI_execute((const char *)sql, false, 0) < 0)
			elog(ERROR, "sift._test_agg_check: the statement failed");
		*rows = SPI_processed;
		*cols = SPI_tuptable != NULL ? SPI_tuptable->tupdesc->natts : 0;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_value(uint64 row, int col, char **result, SiftErrBuf *err);
SiftStatus
sift_check_value(uint64 row, int col, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = SPI_getvalue(SPI_tuptable->vals[row], SPI_tuptable->tupdesc, col);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_rls(const char *sql, bool *result, SiftErrBuf *err);
SiftStatus
sift_check_rls(const char *sql, bool *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		PlannerInfo *root = makeNode(PlannerInfo);
		RawStmt *raw = linitial(pg_parse_query((const char *)sql));
		root->parse =
			linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, (const char *)sql, NULL, 0, NULL));
		root->planner_cxt = CurrentMemoryContext;
		*result = agg_query_has_rls(root);
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftTestTable *
sift_test_load_rows(MemoryContext cx, EState *estate, Oid indexoid)
{
	SiftTestTable *t = MemoryContextAllocZero(cx, sizeof(SiftTestTable));
	Relation	index = index_open(indexoid, AccessShareLock);
	Relation	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	MemoryContext old = MemoryContextSwitchTo(cx);
	TableScanDesc scan = sift_table_beginscan(heap, estate->es_snapshot, 0, NULL);
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	int			cap = 1024;

	t->nkeys = index->rd_index->indnatts;
	for (int i = 0; i < t->nkeys; i++)
		t->keys[i] = index->rd_index->indkey.values[i];
	t->desc = CreateTupleDescCopy(RelationGetDescr(heap));
	t->rows = palloc(cap * sizeof(HeapTuple));
	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		if (t->nrows == cap)
			t->rows = repalloc(t->rows, (cap *= 2) * sizeof(HeapTuple));
		t->rows[t->nrows++] = ExecCopySlotHeapTuple(slot);
	}
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	MemoryContextSwitchTo(old);
	table_close(heap, AccessShareLock);
	index_close(index, AccessShareLock);
	return t;
}

extern SiftStatus sift_check_rows(uint64 oid, MemoryContext ctx, EState *es, AttrNumber *atts,
								  TupleDesc *desc, int *count, HeapTuple **result, uint64 *length,
								  SiftErrBuf *err);
SiftStatus
sift_check_rows(uint64 oid, MemoryContext ctx, EState *es, AttrNumber *atts, TupleDesc *desc, int *count,
				HeapTuple **result, uint64 *length, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		const SiftTestTable *table = sift_test_load_rows(ctx, es, (Oid) oid);

		*count = table->nkeys;
		memcpy(atts, table->keys, table->nkeys * sizeof(AttrNumber));
		*desc = table->desc;
		*result = table->rows;
		*length = table->nrows;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_attribute(HeapTuple tuple, int att, TupleDesc desc, bool *isnull, Datum *value,
									   SiftErrBuf *err);
SiftStatus
sift_check_attribute(HeapTuple tuple, int att, TupleDesc desc, bool *isnull, Datum *value, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*value = heap_getattr(tuple, att, desc, isnull);
		if (!*isnull && TupleDescAttr(desc, att - 1)->atttypid == NUMERICOID)
			*value = NumericGetDatum(DatumGetNumeric(*value));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_filter(uint64 oid, const char *sql, Datum value, bool isnull,
									SiftAggInput *input, SiftAggVexpr *expr, int *att, bool *ok,
									SiftErrBuf *err);
SiftStatus
sift_check_filter(uint64 oid, const char *sql, Datum value, bool isnull, SiftAggInput *input,
				  SiftAggVexpr *expr, int *att, bool *ok, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Relation index = index_open(sift_rel_must_exist((Oid)oid), AccessShareLock);
		const Oid heapoid = index->rd_index->indrelid;
		Oid argtypes[1] = {INT8OID};
		RawStmt *raw = linitial(pg_parse_query(
			psprintf("SELECT 1 FROM %s WHERE %s", quote_qualified_identifier(NULL, get_rel_name(heapoid)),
					 (const char *)sql)));
		Query *q = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, "", argtypes, 1, NULL));
		List *quals = make_ands_implicit((Expr *)eval_const_expressions(NULL, q->jointree->quals));
		ParamListInfo params = makeParamList(1);
		SiftAggInput plan_in;
		SiftAggVexpr plan_prog;

		sift_test_bridge_init();
		params->params[0] = (ParamExternData){
			.value = (Datum)value, .isnull = isnull, .pflags = PARAM_FLAG_CONST, .ptype = INT8OID};
		sift_agg_input_init_rel(&plan_in, index);
		sift_agg_input_init_rel((SiftAggInput *)input, index);
		index_close(index, AccessShareLock);
		*att = get_attnum(heapoid, "id");
		*ok = sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, NULL, &plan_in, &plan_prog) &&
			  sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, params, (SiftAggInput *)input,
								   (SiftAggVexpr *)expr);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_metadata(TupleDesc desc, int att, uint64 *oid, int64 *typmod, int64 *length,
									  bool *byval);
SiftStatus
sift_check_metadata(TupleDesc desc, int att, uint64 *oid, int64 *typmod, int64 *length, bool *byval)
{
	Form_pg_attribute at = TupleDescAttr(desc, att - 1);
	*oid = at->atttypid;
	*typmod = at->atttypmod;
	*length = at->attlen;
	*byval = at->attbyval;
	return SIFT_STATUS_OK;
}

extern SiftStatus sift_check_name(uint64 oid, char **result, SiftErrBuf *err);
SiftStatus
sift_check_name(uint64 oid, char **result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = get_rel_name(oid);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_type(uint64 oid, int att, uint64 *result, SiftErrBuf *err);
SiftStatus
sift_check_type(uint64 oid, int att, uint64 *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		*result = get_atttype(oid, att);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_upper(int mask, PlannerInfo *root, int64 stage, RelOptInfo *input,
								   RelOptInfo *output, void *extra, SiftErrBuf *err);
SiftStatus
sift_check_upper(int mask, PlannerInfo *root, int64 stage, RelOptInfo *input, RelOptInfo *output, void *extra,
				 SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (mask & 1)
			sift_agg_topn_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
		if (mask & 2)
			sift_agg_window_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
		if (mask & 4)
			sift_agg_stream_upper_paths(root, (UpperRelationKind)stage, input, output, extra);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_rel(int mask, PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, uint64 id,
								 int64 *preds, int64 *rest, double *before,
								 double *after, bool *ok, bool *found, SiftErrBuf *err);
SiftStatus
sift_check_rel(int mask, PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, uint64 id,
			   int64 *preds, int64 *rest, double *before, double *after,
			   bool *ok, bool *found, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		if (mask & 8)
			sift_agg_sip_rel_paths((PlannerInfo *)root, rel, (Index)id, rte);
		if ((mask & 16) && rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_RELATION)
			foreach_ptr (IndexOptInfo, ix, rel->indexlist)
			{
				const char *nm = get_rel_name(ix->indexoid);
				const size_t ln = nm ? strlen(nm) : 0;
				if (ln > 4 && strcmp(nm + ln - 4, "_agg") == 0)
				{
					SiftAggCardQuery cq;
					sift_agg_card_query(rel->baserestrictinfo, (Index)id, ix, &cq);
					*preds = cq.q.npreds;
					*rest = list_length(cq.rest);
					*before = rel->rows;
					*ok = sift_agg_card_rel((PlannerInfo *)root, rel, ix, &sift_test_card_view);
					*after = rel->rows;
					*found = true;
					break;
				}
			}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_check_guards(int *result, SiftErrBuf *err);
SiftStatus
sift_check_guards(int *result, SiftErrBuf *err)
{
	SiftStatus st;
	SIFT_HOST_TRY(err, st)
	{
		Param *ext = makeNode(Param), *exec = makeNode(Param);
		OpExpr *opx = makeNode(OpExpr);
		IndexOptInfo ix = {0};
		int w = 0;
		ext->paramkind = PARAM_EXTERN;
		exec->paramkind = PARAM_EXEC;
		opx->args = list_make2(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true), ext);
		w += !agg_node_has_extern_param((Node *)opx) + agg_node_has_extern_param((Node *)exec) +
			 agg_node_has_extern_param(NULL);
		w += agg_node_has_extern_param(
			(Node *)list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true)));
		w += agg_eflags_rescannable(0) + agg_eflags_rescannable(EXEC_FLAG_EXPLAIN_ONLY) +
			 !agg_eflags_rescannable(EXEC_FLAG_REWIND);
		w += !agg_eflags_rescannable(EXEC_FLAG_BACKWARD) +
			 !agg_eflags_rescannable(EXEC_FLAG_MARK | EXEC_FLAG_SKIP_TRIGGERS) + !agg_index_complete(&ix);
		ix.hypothetical = true;
		w += agg_index_complete(&ix);
		ix.hypothetical = false;
		ix.indpred = list_make1(makeBoolConst(true, false));
		w += agg_index_complete(&ix);
		ix.predOK = true;
		w += !agg_index_complete(&ix);
		ix.ncolumns = 3;
		ix.indexkeys = (int[]){2, 0, 5};
		w += (agg_index_col(&ix, 2) != 0) + (agg_index_col(&ix, 5) != 2) + (agg_index_col(&ix, 3) != -1) +
			 (agg_index_col(&ix, 0) != -1);
		*result = w;
	}
	SIFT_HOST_CATCH();
	return st;
}

void
sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff)
{
	const ParLocal *l = r->local;
	const SiftAggGroup *g = l->g;
	uint64 groups = 0;
	Size source = 0;
	for (uint32 i = 0; i < l->env->nsources; i++)
		if (l->env->scan[i] != NULL)
			source += GetMemoryChunkSpace(l->env->scan[i]);
	for (int s = 0; s < g->nsets; s++)
		groups += g->set[s].cmp ? g->set[s].cmp->count : g->set[s].ht.count;
	elog(LOG,
		 "ADMIT %d %d %s seg=%u gen=%u slot=%d worker=%d class=%d grant=%zu effective=" UINT64_FORMAT
		 " live=%zu query=%zu direct=%zu source=%zu groups=" UINT64_FORMAT " cap=" UINT64_FORMAT
		 " merge=" UINT64_FORMAT " rows=" UINT64_FORMAT " grans=" UINT64_FORMAT " claims=" UINT64_FORMAT
		 " exported=" UINT64_FORMAT,
		 sift_test_phase_gate, MyProcPid, handoff ? "handoff" : "input", r->hdr->seg_handle,
		 r->hdr->rescan_gen, r->pid, IsParallelWorker(), g->mt.cls, g->mt.budget, g->budget,
		 MemoryContextMemAllocated(l->cx, true), MemoryContextMemAllocated(l->env->cx, true),
		 MemoryContextMemAllocated(l->env->cx, false), source, groups, r->export_cap,
		 sift_agg_par_share(r->hdr), r->stats.rows_scanned, r->stats.grans_scanned, r->stats.morsels_stolen,
		 r->ring_recs);
	sift_test_phase_wait(handoff ? SIFT_TEST_PHASE_AGG_HANDOFF : SIFT_TEST_PHASE_AGG_INPUT);
}

extern PGDLLEXPORT void sift_radix_test_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void
sift_radix_test_worker(dsm_segment *seg, shm_toc *toc)
{
	SIFT_RS_CALL(NULL, sift_rs_radix_test_worker(seg, toc, &_sift_eb));
}

PG_FUNCTION_INFO_V1(sift_test_foreign_probes);
Datum
sift_test_foreign_probes(PG_FUNCTION_ARGS)
{
	int64 n = (int64)sift_foreign_probes;
	return PG_GETARG_BOOL(0) ? ((sift_foreign_probes = 0), Int64GetDatum(n)) : Int64GetDatum(n);
}

PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum
sift_test_lateral_plan_stats(PG_FUNCTION_ARGS)
{
	bool reset = PG_GETARG_BOOL(0), nl[5] = {false, false, false, false, false};
	TupleDesc tupdesc;
	int64 st[4] = {0};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "sift_test_lateral_plan_stats requires a composite return type");
	sift_rs_lat_memo_take_stats(reset, st);
	PG_RETURN_DATUM(
		HeapTupleGetDatum(heap_form_tuple(tupdesc,
										  (Datum[]){Int64GetDatum(st[0]), Int64GetDatum(st[1]),
													Int64GetDatum(sift_agg_join_test_try_fact_calls(reset)),
													Int64GetDatum(st[2]), Int64GetDatum(st[3])},
										  nl)));
}

static Datum
test_sql_dispatch(uint32 id, FunctionCallInfo fcinfo)
{
	uint64 res = 0;
	bool is_null = false;
	SIFT_RS_CALL(NULL, sift_rs_test_sql_dispatch(id, fcinfo, &res, &is_null, &_sift_eb));
	if (is_null)
		PG_RETURN_NULL();
	return (Datum)res;
}

#define SIFT_TEST_SQL(fn, id)                                                                                \
	PG_FUNCTION_INFO_V1(fn);                                                                                 \
	Datum fn(PG_FUNCTION_ARGS)                                                                               \
	{                                                                                                        \
		return test_sql_dispatch((id), fcinfo);                                                              \
	}
SIFT_TEST_SQL(sift_test_ht_grow, 1)
SIFT_TEST_SQL(sift_test_ht_ext, 2) SIFT_TEST_SQL(sift_test_dist_set, 3) SIFT_TEST_SQL(
	sift_test_ht_text_groups, 4) SIFT_TEST_SQL(sift_test_salted_ht, 5) SIFT_TEST_SQL(sift_test_agg_cost, 6)
	SIFT_TEST_SQL(sift_test_stream_exec, 7) SIFT_TEST_SQL(sift_test_apipe, 8) SIFT_TEST_SQL(
		sift_test_apipe_filter, 9) SIFT_TEST_SQL(sift_test_sip_adapt, 10) SIFT_TEST_SQL(sift_test_sip, 11)
		SIFT_TEST_SQL(sift_test_sip_filter, 12) SIFT_TEST_SQL(sift_test_du_stats, 13)
			SIFT_TEST_SQL(sift_test_du_bucket, 14) SIFT_TEST_SQL(sift_test_sorts,
																 15) SIFT_TEST_SQL(sift_test_dist_cells, 16)
				SIFT_TEST_SQL(sift_test_aggkern_equiv, 17) SIFT_TEST_SQL(sift_test_aggkern_level, 18)
					SIFT_TEST_SQL(sift_test_agg_explain, 19) SIFT_TEST_SQL(sift_test_window, 20)
						SIFT_TEST_SQL(sift_test_window_stats, 21) SIFT_TEST_SQL(sift_test_window_tail_tie, 22)
							SIFT_TEST_SQL(sift_test_vexpr, 23) SIFT_TEST_SQL(sift_test_vexpr_compiles, 24)
								SIFT_TEST_SQL(sift_test_radix_par, 25) SIFT_TEST_SQL(sift_test_store_rows, 26)
									SIFT_TEST_SQL(sift_test_store_ops, 27) SIFT_TEST_SQL(sift_test_topn, 28)
										SIFT_TEST_SQL(sift_test_topn_stats, 29)
											SIFT_TEST_SQL(sift_test_f64_order, 30)
												SIFT_TEST_SQL(sift_test_agg_guards, 31)
													SIFT_TEST_SQL(sift_test_agg_query_rls, 32)
														SIFT_TEST_SQL(sift_test_agg_filter, 33)
															SIFT_TEST_SQL(sift_test_agg_check, 34)
																SIFT_TEST_SQL(sift_test_agg_card, 35)

#endif
