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
#include "agg/cost/card.h"
#include "agg/cost/model.h"
#include "agg/distinct/u64.h"
#include "agg/explain.h"
#include "agg/group/cmp.h"
#include "agg/group/int.h"
#include "agg/ht/rec.h"
#include "agg/join/plan.h"
#include "agg/lateral_memo.h"
#include "agg/par/fold.h"
#include "agg/par/radix.h"
#include "agg/safety.h"
#include "agg/sip_scan.h"
#include "agg/stream.h"
#include "agg/topn/topn.h"
#include "agg/vexpr/vexpr.h"
#include "agg/win/window.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/explain.h"
#include "core/float4.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "core/test_phase.h"
#include "core/zoneoff.h"
#include "host_pg/ffi_pg.h"

SiftDuStats sift_du_stats;

typedef struct SiftTestPgArgs {
	void	   *p0, *p1, *p2, *p3;
	uint64		u0, u1, u2, u3;
	int64		i0, i1;
	int32		n0, n1;
	double		f0, f1;
	bool		b0, b1;
} SiftTestPgArgs;

extern SiftStatus sift_rs_test_sql_dispatch(uint32 id, void *fcinfo, uint64 *res_out, bool *is_null_out, SiftErrBuf *err);
extern SiftStatus sift_rs_radix_test_worker(void *seg, void *toc, SiftErrBuf *err);
extern void sift_rs_bridge_upper_hook(void *root, int stage, void *input_rel, void *output_rel, void *extra);
extern void sift_rs_bridge_rel_hook(void *root, void *rel, uint32 rti, void *rte);
extern void sift_rs_lat_memo_take_stats(bool reset, int64 *out);
extern SiftStatus sift_test_pg_op(uint32 op, SiftTestPgArgs *a, SiftErrBuf *err);

static create_upper_paths_hook_type prev_test_upper_hook;
static set_rel_pathlist_hook_type prev_test_rel_hook;

static void bridge_upper_tramp(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra) {
	if (prev_test_upper_hook != NULL)
		prev_test_upper_hook(root, stage, input_rel, output_rel, extra);
	sift_rs_bridge_upper_hook(root, (int) stage, input_rel, output_rel, extra);
}

static void bridge_rel_tramp(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte) {
	if (prev_test_rel_hook != NULL)
		prev_test_rel_hook(root, rel, rti, rte);
	sift_rs_bridge_rel_hook(root, rel, (uint32) rti, rte);
}

static void test_pg_datum_op(SiftTestPgArgs *a) {
	if (a->n0 == 8) {
		bool		bad = false;
		int64		p10 = 1;
		for (int i = 0; i < a->n1; i++)
			p10 *= 10;
		a->i0 = sift_numeric_int8(sift_numeric_mul(DatumGetNumeric((Datum) a->u0), int64_to_numeric(p10), &bad), &bad);
	} else if (a->n0 == 10) {
		bool		varlena;
		getTypeOutputInfo((Oid) a->n1, (Oid *) &a->u0, &varlena);
	} else
		(void) (a->n0 == 0 ? (void) (a->p0 = DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) a->u0))) :
				a->n0 == 1 ? (void) (a->p0 = DatumGetCString(DirectFunctionCall1(timestamp_out, TimestampGetDatum((int64) a->u0)))) :
				a->n0 == 2 ? (void) (a->p0 = DatumGetCString(DirectFunctionCall1(timestamptz_out, TimestampGetDatum((int64) a->u0)))) :
				a->n0 == 3 ? (void) (a->p0 = float8out_internal(a->f0)) :
				a->n0 == 4 ? (void) (a->p0 = OidOutputFunctionCall((Oid) a->n1, (Datum) a->u0)) :
				a->n0 == 5 ? (void) (a->b0 = DatumGetBool(DirectFunctionCall2(jsonb_exists, (Datum) a->u0, CStringGetTextDatum((const char *) a->p1)))) :
				a->n0 == 6 ? (void) (a->b0 = numeric_is_nan(DatumGetNumeric((Datum) a->u0))) :
				a->n0 == 7 ? (void) (a->u0 = (uint64) NumericGetDatum(int64_div_fast_to_numeric(a->i0, a->n1))) :
				(void) (a->u0 = (uint64) sift_f4_datum(a->f0)));
}

static void test_pg_op12(SiftTestPgArgs *a) {
	if (a->n0 == 0) {
		ParallelContext *pcxt;
		void	   *sh_p, *coord;
		EnterParallelMode();
		pcxt = CreateParallelContext("pg_sift", "sift_radix_test_worker", a->n1);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size) a->u0);
		shm_toc_estimate_chunk(&pcxt->estimator, (Size) a->u1 + SIFT_PAR_SHM_ALIGN);
		shm_toc_estimate_keys(&pcxt->estimator, 2);
		InitializeParallelDSM(pcxt);
		if (pcxt->seg == NULL)
			elog(ERROR, "no shared memory for the parallel test");
		sh_p = (void *) TYPEALIGN(SIFT_PAR_SHM_ALIGN, (uintptr_t) shm_toc_allocate(pcxt->toc, (Size) a->u1 + SIFT_PAR_SHM_ALIGN));
		memcpy(sh_p, a->p0, (Size) a->u1);
		coord = sift_par_coord_init(shm_toc_allocate(pcxt->toc, (Size) a->u0), pcxt->seg, (uint32) a->u2, a->n1, (uint32) a->i0, (uint32) a->i1);
		shm_toc_insert(pcxt->toc, UINT64CONST(0x5200000000000001), coord);
		shm_toc_insert(pcxt->toc, UINT64CONST(0x5200000000000002), sh_p);
		LaunchParallelWorkers(pcxt);
		a->p1 = pcxt, a->p2 = coord, a->p3 = sift_par_leader_queues((SiftParCoord *) coord, pcxt->seg, pcxt), a->n1 = pcxt->nworkers_launched;
	} else if (a->n0 == 1) {
		SiftParCoord *coord = (SiftParCoord *) a->p2;
		int			spilled = 0;
		WaitForParallelWorkersToFinish((ParallelContext *) a->p1);
		for (uint32 i = 0; i < coord->n_parts; i++)
			spilled += (int) pg_atomic_read_u32(&coord->parts[i].spilled);
		a->u0 = pg_atomic_read_u64(&coord->total_rows_scanned), a->u1 = pg_atomic_read_u64(&coord->total_groups_out);
		a->u2 = (uint64) Min(pg_atomic_read_u32(&coord->next_free_chunk), coord->max_chunks);
		a->i0 = (int64) coord->n_parts, a->i1 = (int64) spilled;
		DestroyParallelContext((ParallelContext *) a->p1);
		ExitParallelMode();
	} else if (a->n0 == 2)
		a->p2 = shm_toc_lookup((shm_toc *) a->p1, UINT64CONST(0x5200000000000001), false),
			a->p3 = shm_toc_lookup((shm_toc *) a->p1, UINT64CONST(0x5200000000000002), false),
			a->u0 = (uint64) (uintptr_t) sift_par_worker_attach((SiftParCoord *) a->p2, (dsm_segment *) a->p0);
	else
		(void) (a->n0 == 3 ? (shm_mq_detach((shm_mq_handle *) (uintptr_t) a->u0), 0) :
				a->n0 == 4 ? (sift_radix_drain((shm_mq_handle **) a->p0, a->n1, (SiftRadixConsume) a->p1, a->p2), 0) :
				a->n0 == 5 ? (pg_atomic_fetch_add_u64(&((SiftParCoord *) a->p0)->total_rows_scanned, a->u0), 0) :
				(pg_atomic_fetch_add_u64(&((SiftParCoord *) a->p0)->total_groups_out, a->u0), 0));
}

static void test_pg_op13_14(uint32 op, SiftTestPgArgs *a) {
	if (op == 13) {
		if (a->n0 == 0)
			LockRelationOid((Oid) a->u0, AccessShareLock), a->p0 = (void *) sift_store_ops_for_oid((Oid) a->u0, a->b0);
		else if (a->n0 == 1) {
			Relation	rel = a->b0 ? table_open((Oid) a->u0, AccessShareLock) : index_open((Oid) a->u0, AccessShareLock);
			a->b0 ? sift_agg_input_init_table((SiftAggInput *) a->p0, rel) : sift_agg_input_init_rel((SiftAggInput *) a->p0, rel);
			relation_close(rel, NoLock);
		} else if (a->n0 == 2) {
			EState	   *es = CreateExecutorState();
			es->es_snapshot = GetActiveSnapshot(), a->p0 = es, a->p1 = MemoryContextSwitchTo(es->es_query_cxt);
		} else if (a->n0 == 3)
			MemoryContextSwitchTo((MemoryContext) a->p1), FreeExecutorState((EState *) a->p0);
		else if (a->n0 == 4) {
			const Oid	typid = (Oid) a->u0;
			Datum		d = typid == INT2OID ? Int16GetDatum((int16) a->i0) : typid == INT4OID ? Int32GetDatum((int32) a->i0) : Int64GetDatum(a->i0);
			OpExpr	   *opx = (OpExpr *) make_opclause(OpernameGetOprid(list_make1(makeString(">")), typid, typid), BOOLOID, false,
													   (Expr *) makeVar(1, a->n1, typid, -1, InvalidOid, 0),
													   (Expr *) makeConst(typid, -1, InvalidOid, typid == INT2OID ? 2 : typid == INT4OID ? 4 : 8, d, false, true),
													   InvalidOid, InvalidOid);
			set_opfuncid(opx);
			a->b0 = sift_agg_vexpr_quals(CurrentMemoryContext, list_make1(opx), 1, NULL, (SiftAggInput *) a->p0, (SiftAggVexpr *) a->p1);
		} else if (a->n0 == 5)
			sift_agg_input_bind((SiftAggInput *) a->p0, (EState *) a->p1);
		return;
	}
	if (a->n0 == 4) {
		if (SPI_execute((const char *) a->p0, false, 0) < 0)
			elog(ERROR, "sift._test_agg_check: the statement failed");
		a->u0 = SPI_processed, a->n1 = SPI_tuptable != NULL ? SPI_tuptable->tupdesc->natts : 0;
	} else if (a->n0 <= 5)
		(void) (a->n0 == 0 ? SPI_connect() : a->n0 == 1 ? SPI_finish() : a->n0 == 2 ? (prev_test_upper_hook = create_upper_paths_hook, prev_test_rel_hook = set_rel_pathlist_hook, create_upper_paths_hook = bridge_upper_tramp, set_rel_pathlist_hook = bridge_rel_tramp, a->b0 ? sift_store_ops_unregister((const SiftStoreOps *) a->p0) : sift_store_ops_register((const SiftStoreOps *) a->p0), 0) : a->n0 == 3 ? (create_upper_paths_hook = prev_test_upper_hook, set_rel_pathlist_hook = prev_test_rel_hook, sift_store_ops_register((const SiftStoreOps *) a->p0), 0) : (a->p0 = SPI_getvalue(SPI_tuptable->vals[a->u0], SPI_tuptable->tupdesc, a->n1), 0));
	else if (a->n0 == 6) {
		PlannerInfo *root = makeNode(PlannerInfo);
		RawStmt    *raw = linitial(pg_parse_query((const char *) a->p0));
		root->parse = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, (const char *) a->p0, NULL, 0, NULL));
		root->planner_cxt = CurrentMemoryContext;
		a->b0 = agg_query_has_rls(root);
	} else if (a->n0 == 7) {
		Relation	index = index_open((Oid) a->u0, AccessShareLock), heap = table_open(index->rd_index->indrelid, AccessShareLock);
		MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p0);
		TableScanDesc scan = sift_table_beginscan(heap, ((EState *) a->p1)->es_snapshot, 0, NULL);
		TupleTableSlot *slot = table_slot_create(heap, NULL);
		int			cap = 1024, nrows = 0;
		HeapTuple  *rows = palloc(cap * sizeof(HeapTuple));
		a->n1 = index->rd_index->indnatts;
		for (int i = 0; i < a->n1; i++)
			((AttrNumber *) a->p2)[i] = index->rd_index->indkey.values[i];
		a->p3 = CreateTupleDescCopy(RelationGetDescr(heap));
		while (table_scan_getnextslot(scan, ForwardScanDirection, slot)) {
			if (nrows == cap)
				rows = repalloc(rows, (cap *= 2) * sizeof(HeapTuple));
			rows[nrows++] = ExecCopySlotHeapTuple(slot);
		}
		ExecDropSingleTupleTableSlot(slot);
		table_endscan(scan);
		MemoryContextSwitchTo(old);
		table_close(heap, AccessShareLock);
		index_close(index, AccessShareLock);
		a->p1 = rows, a->u1 = (uint64) nrows;
	} else if (a->n0 == 8)
		a->u0 = (uint64) heap_getattr((HeapTuple) a->p0, (AttrNumber) a->n1, (TupleDesc) a->p1, &a->b0);
	else if (a->n0 == 9) {
		Relation	index = index_open(sift_rel_must_exist((Oid) a->u0), AccessShareLock);
		const Oid	heapoid = index->rd_index->indrelid;
		Oid			argtypes[1] = {INT8OID};
		RawStmt    *raw = linitial(pg_parse_query(psprintf("SELECT 1 FROM %s WHERE %s", quote_qualified_identifier(NULL, get_rel_name(heapoid)), (const char *) a->p0)));
		Query	   *q = linitial_node(Query, pg_analyze_and_rewrite_fixedparams(raw, "", argtypes, 1, NULL));
		List	   *quals = make_ands_implicit((Expr *) eval_const_expressions(NULL, q->jointree->quals));
		ParamListInfo params = makeParamList(1);
		SiftAggInput plan_in;
		SiftAggVexpr plan_prog;
		params->params[0] = (ParamExternData) {.value = (Datum) a->u1, .isnull = a->b0, .pflags = PARAM_FLAG_CONST, .ptype = INT8OID};
		sift_agg_input_init_rel(&plan_in, index);
		sift_agg_input_init_rel((SiftAggInput *) a->p1, index);
		index_close(index, AccessShareLock);
		a->n1 = get_attnum(heapoid, "id");
		a->b1 = sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, NULL, &plan_in, &plan_prog) &&
			sift_agg_vexpr_quals(CurrentMemoryContext, quals, 1, params, (SiftAggInput *) a->p1, (SiftAggVexpr *) a->p2);
	} else if (a->n0 == 10) {
		Form_pg_attribute at = TupleDescAttr((TupleDesc) a->p0, a->n1 - 1);
		a->u0 = at->atttypid, a->i0 = at->atttypmod, a->i1 = at->attlen, a->b0 = at->attbyval;
	} else if (a->n0 == 11 || a->n0 == 12)
		(void) (a->n0 == 11 ? (void) (a->p0 = (void *) get_rel_name((Oid) a->u0)) : (void) (a->u0 = get_atttype((Oid) a->u0, a->n1)));
	else if (a->n0 == 13) {
		if (a->n1 & 1)
			sift_agg_topn_upper_paths((PlannerInfo *) a->p0, (UpperRelationKind) a->i0, (RelOptInfo *) a->p1, (RelOptInfo *) a->p2, a->p3);
		if (a->n1 & 2)
			sift_agg_window_upper_paths((PlannerInfo *) a->p0, (UpperRelationKind) a->i0, (RelOptInfo *) a->p1, (RelOptInfo *) a->p2, a->p3);
		if (a->n1 & 4)
			sift_agg_stream_upper_paths((PlannerInfo *) a->p0, (UpperRelationKind) a->i0, (RelOptInfo *) a->p1, (RelOptInfo *) a->p2, a->p3);
	} else if (a->n0 == 14) {
		RelOptInfo *rel = (RelOptInfo *) a->p1;
		RangeTblEntry *rte = (RangeTblEntry *) a->p2;
		if (a->n1 & 8)
			sift_agg_sip_rel_paths((PlannerInfo *) a->p0, rel, (Index) a->u0, rte);
		if ((a->n1 & 16) && rel->reloptkind == RELOPT_BASEREL && rte->rtekind == RTE_RELATION)
			foreach_ptr(IndexOptInfo, ix, rel->indexlist) {
				const char *nm = get_rel_name(ix->indexoid);
				const size_t ln = nm ? strlen(nm) : 0;
				if (ln > 4 && strcmp(nm + ln - 4, "_agg") == 0) {
					SiftAggCardQuery cq;
					sift_agg_card_query(rel->baserestrictinfo, (Index) a->u0, ix, &cq);
					a->i0 = cq.q.npreds, a->i1 = list_length(cq.rest), a->f0 = rel->rows;
					a->b0 = sift_agg_card_rel((PlannerInfo *) a->p0, rel, ix, (const SiftCardStatsView *) a->p3);
					a->f1 = rel->rows, a->b1 = true;
					break;
				}
			}
	} else if (a->n0 == 15) {
		Param	   *ext = makeNode(Param), *exec = makeNode(Param);
		OpExpr	   *opx = makeNode(OpExpr);
		IndexOptInfo ix = {0};
		int			w = 0;
		ext->paramkind = PARAM_EXTERN, exec->paramkind = PARAM_EXEC;
		opx->args = list_make2(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true), ext);
		w += !agg_node_has_extern_param((Node *) opx) + agg_node_has_extern_param((Node *) exec) + agg_node_has_extern_param(NULL);
		w += agg_node_has_extern_param((Node *) list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true)));
		w += agg_eflags_rescannable(0) + agg_eflags_rescannable(EXEC_FLAG_EXPLAIN_ONLY) + !agg_eflags_rescannable(EXEC_FLAG_REWIND);
		w += !agg_eflags_rescannable(EXEC_FLAG_BACKWARD) + !agg_eflags_rescannable(EXEC_FLAG_MARK | EXEC_FLAG_SKIP_TRIGGERS) + !agg_index_complete(&ix);
		ix.hypothetical = true, w += agg_index_complete(&ix);
		ix.hypothetical = false, ix.indpred = list_make1(makeBoolConst(true, false)), w += agg_index_complete(&ix);
		ix.predOK = true, w += !agg_index_complete(&ix);
		ix.ncolumns = 3, ix.indexkeys = (int[]) {2, 0, 5};
		w += (agg_index_col(&ix, 2) != 0) + (agg_index_col(&ix, 5) != 2) + (agg_index_col(&ix, 3) != -1) + (agg_index_col(&ix, 0) != -1);
		a->n1 = w;
	}
}

SiftStatus sift_test_pg_op(uint32 op, SiftTestPgArgs *a, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			FunctionCallInfo fc = (FunctionCallInfo) a->p0;
			a->n1 = fc->nargs;
			a->b0 = a->n0 >= fc->nargs || fc->args[a->n0].isnull;
			a->u0 = a->b0 ? 0 : (uint64) fc->args[a->n0].value;
		} else if (op == 2)
			(void) (a->n0 == 0 ? (void) (a->p0 = text_to_cstring(DatumGetTextPP((Datum) a->u0))) : (void) (a->u0 = (uint64) PointerGetDatum(cstring_to_text((const char *) a->p0))));
		else if (op == 3) {
			Datum	   *d = NULL;
			bool	   *nl = NULL;
			int			cnt = 0;
			Oid			oid = (Oid) a->n0;
			int16		len = (oid == INT4OID || oid == DATEOID) ? 4 : oid == BOOLOID ? 1 : (oid == TEXTOID || oid == JSONBOID || oid == NUMERICOID) ? -1 : 8;
			deconstruct_array(DatumGetArrayTypeP((Datum) a->u0), oid, len, len > 0, len == 8 ? 'd' : len == 1 ? 'c' : 'i', &d, &nl, &cnt);
			a->p0 = d, a->p1 = nl, a->n1 = cnt;
		} else if (op == 4)
			InitMaterializedSRF((FunctionCallInfo) a->p0, 0), a->p1 = ((FunctionCallInfo) a->p0)->resultinfo;
		else if (op == 5)
			tuplestore_putvalues(((ReturnSetInfo *) a->p0)->setResult, ((ReturnSetInfo *) a->p0)->setDesc, (Datum *) a->p1, (bool *) a->p2);
		else if (op == 6) {
			TupleDesc	td;
			if (get_call_result_type((FunctionCallInfo) a->p0, NULL, &td) != TYPEFUNC_COMPOSITE)
				elog(ERROR, "return type must be a row type");
			a->u0 = (uint64) HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(td), (Datum *) a->p1, (bool *) a->p2));
		} else if (op == 7) {
			int			dims[1] = {a->n0}, lbs[1] = {1};
			a->u0 = (uint64) PointerGetDatum(a->n1 == INT8OID ? construct_array_builtin((Datum *) a->p0, a->n0, INT8OID) :
											 construct_md_array((Datum *) a->p0, (bool *) a->p1, 1, dims, lbs, TEXTOID, -1, false, TYPALIGN_INT));
		} else if (op == 8)
			test_pg_datum_op(a);
		else if (op == 9) {
			if (a->n0 == 0)
				CHECK_FOR_INTERRUPTS();
			else if (a->n0 == 1)
				ereport(ERROR, (errcode(a->n1 ? a->n1 : ERRCODE_INTERNAL_ERROR), errmsg("%s", (const char *) a->p0)));
			else
				(void) (a->n0 == 2 ? (void) (a->p0 = palloc_aligned(a->u0, a->u1 ? a->u1 : 8, a->b0 ? MCXT_ALLOC_ZERO : 0)) :
						a->n0 == 3 ? (void) (a->p0 = AllocSetContextCreate(CurrentMemoryContext, "sift test ctx", ALLOCSET_SMALL_SIZES)) :
						a->n0 == 4 ? MemoryContextDelete((MemoryContext) a->p0) :
						a->n0 == 5 ? (void) (a->p1 = MemoryContextSwitchTo((MemoryContext) a->p0)) :
						a->n0 == 6 ? (void) (a->i0 = (int64) work_mem) :
						a->n0 == 7 ? (void) (a->p0 = zone_open(CurrentMemoryContext, session_timezone)) :
						(void) (a->p0 = CurrentMemoryContext));
		} else if (op == 10) {
			ExplainState *es = NewExplainState();
			es->analyze = true, es->verbose = a->b1, es->format = a->b0 ? EXPLAIN_FORMAT_JSON : EXPLAIN_FORMAT_TEXT, es->indent = 1;
			ExplainBeginOutput(es);
			sift_agg_explain(es, (const SiftAggExplainStats *) a->p0, "avx512", a->n0, a->n0);
			ExplainEndOutput(es);
			a->p1 = es->str->data;
		} else if (op == 11) {
			if (a->n0 == 0) {
				Cost		st_c = 0.0, tot_c = 0.0;
				a->n1 = sift_agg_choose_workers((const SiftCostInputs *) a->p0, a->f0, a->b0, a->b1, 0.0, a->n1, &st_c, &tot_c);
				a->f0 = st_c, a->f1 = tot_c;
			} else if (a->n0 == 1) {
				SiftAggSpec *spec = (SiftAggSpec *) a->p0;
				TupleDesc	td = CreateTemplateTupleDesc(spec->nkeys + spec->naggs);
				if (spec->nkeys > 0)
					TupleDescInitEntry(td, 1, "k", INT4OID, -1, 0);
				for (int j = 0; j < spec->naggs; j++)
					TupleDescInitEntry(td, spec->nkeys + 1 + j, "n", INT8OID, -1, 0);
				sift_tupdesc_finalize(td);
				a->p1 = sift_agg_group_new(spec, CurrentMemoryContext, BlessTupleDesc(td));
			} else if (a->n0 == 2) {
				SiftVexprCtx *ctx;
				sift_aggkern_init();
				ctx = sift_vexpr_ctx_new(CurrentMemoryContext);
				sift_vexpr_eval(ctx, (const SiftVexprProg *) a->p0, (const SiftVexprIn *) a->p1, (const uint64 *) a->p2, (uint16) a->n1, (SiftVexprOut *) a->p3);
				a->p0 = ctx;
			} else if (a->n0 == 3)
				sift_vexpr_ctx_free((SiftVexprCtx *) a->p0);
		} else if (op == 12)
			test_pg_op12(a);
		else
			test_pg_op13_14(op, a);
	} SIFT_HOST_CATCH();
	return st;
}

void sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff) {
	const ParLocal *l = r->local;
	const SiftAggGroup *g = l->g;
	uint64		groups = 0;
	Size		source = 0;
	for (uint32 i = 0; i < l->env->nsources; i++)
		if (l->env->scan[i] != NULL)
			source += GetMemoryChunkSpace(l->env->scan[i]);
	for (int s = 0; s < g->nsets; s++)
		groups += g->set[s].cmp ? g->set[s].cmp->count : g->set[s].ht.count;
	elog(LOG, "ADMIT %d %d %s seg=%u gen=%u slot=%d worker=%d class=%d grant=%zu effective=" UINT64_FORMAT
		 " live=%zu query=%zu direct=%zu source=%zu groups=" UINT64_FORMAT " cap=" UINT64_FORMAT " merge=" UINT64_FORMAT
		 " rows=" UINT64_FORMAT " grans=" UINT64_FORMAT " claims=" UINT64_FORMAT " exported=" UINT64_FORMAT,
		 sift_test_phase_gate, MyProcPid, handoff ? "handoff" : "input", r->hdr->seg_handle, r->hdr->rescan_gen,
		 r->pid, IsParallelWorker(), g->mt.cls, g->mt.budget, g->budget, MemoryContextMemAllocated(l->cx, true),
		 MemoryContextMemAllocated(l->env->cx, true), MemoryContextMemAllocated(l->env->cx, false), source, groups,
		 r->export_cap, sift_agg_par_share(r->hdr), r->stats.rows_scanned, r->stats.grans_scanned,
		 r->stats.morsels_stolen, r->ring_recs);
	sift_test_phase_wait(handoff ? SIFT_TEST_PHASE_AGG_HANDOFF : SIFT_TEST_PHASE_AGG_INPUT);
}

extern PGDLLEXPORT void sift_radix_test_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_radix_test_worker(dsm_segment *seg, shm_toc *toc) {
	SIFT_RS_CALL(NULL, sift_rs_radix_test_worker(seg, toc, &_sift_eb));
}

PG_FUNCTION_INFO_V1(sift_test_foreign_probes);
Datum sift_test_foreign_probes(PG_FUNCTION_ARGS) {
	int64		n = (int64) sift_foreign_probes;
	return PG_GETARG_BOOL(0) ? ((sift_foreign_probes = 0), Int64GetDatum(n)) : Int64GetDatum(n);
}

PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum sift_test_lateral_plan_stats(PG_FUNCTION_ARGS) {
	bool		reset = PG_GETARG_BOOL(0), nl[5] = {false, false, false, false, false};
	TupleDesc	tupdesc;
	int64		st[4] = {0};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE, "sift_test_lateral_plan_stats requires a composite return type");
	sift_rs_lat_memo_take_stats(reset, st);
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, (Datum[]) {Int64GetDatum(st[0]), Int64GetDatum(st[1]), Int64GetDatum(sift_agg_join_test_try_fact_calls(reset)), Int64GetDatum(st[2]), Int64GetDatum(st[3])}, nl)));
}

static Datum test_sql_dispatch(uint32 id, FunctionCallInfo fcinfo) {
	uint64		res = 0;
	bool		is_null = false;
	SIFT_RS_CALL(NULL, sift_rs_test_sql_dispatch(id, fcinfo, &res, &is_null, &_sift_eb));
	if (is_null)
		PG_RETURN_NULL();
	return (Datum) res;
}

#define SIFT_TEST_SQL(fn, id) PG_FUNCTION_INFO_V1(fn); Datum fn(PG_FUNCTION_ARGS) { return test_sql_dispatch((id), fcinfo); }
SIFT_TEST_SQL(sift_test_ht_grow, 1) SIFT_TEST_SQL(sift_test_ht_ext, 2) SIFT_TEST_SQL(sift_test_dist_set, 3) SIFT_TEST_SQL(sift_test_ht_text_groups, 4) SIFT_TEST_SQL(sift_test_salted_ht, 5)
SIFT_TEST_SQL(sift_test_agg_cost, 6) SIFT_TEST_SQL(sift_test_stream_exec, 7) SIFT_TEST_SQL(sift_test_apipe, 8) SIFT_TEST_SQL(sift_test_apipe_filter, 9) SIFT_TEST_SQL(sift_test_sip_adapt, 10)
SIFT_TEST_SQL(sift_test_sip, 11) SIFT_TEST_SQL(sift_test_sip_filter, 12) SIFT_TEST_SQL(sift_test_du_stats, 13) SIFT_TEST_SQL(sift_test_du_bucket, 14) SIFT_TEST_SQL(sift_test_sorts, 15)
SIFT_TEST_SQL(sift_test_dist_cells, 16) SIFT_TEST_SQL(sift_test_aggkern_equiv, 17) SIFT_TEST_SQL(sift_test_aggkern_level, 18) SIFT_TEST_SQL(sift_test_agg_explain, 19) SIFT_TEST_SQL(sift_test_window, 20)
SIFT_TEST_SQL(sift_test_window_stats, 21) SIFT_TEST_SQL(sift_test_window_tail_tie, 22) SIFT_TEST_SQL(sift_test_vexpr, 23) SIFT_TEST_SQL(sift_test_vexpr_compiles, 24) SIFT_TEST_SQL(sift_test_radix_par, 25)
SIFT_TEST_SQL(sift_test_store_rows, 26) SIFT_TEST_SQL(sift_test_store_ops, 27) SIFT_TEST_SQL(sift_test_topn, 28) SIFT_TEST_SQL(sift_test_topn_stats, 29) SIFT_TEST_SQL(sift_test_f64_order, 30)
SIFT_TEST_SQL(sift_test_agg_guards, 31) SIFT_TEST_SQL(sift_test_agg_query_rls, 32) SIFT_TEST_SQL(sift_test_agg_filter, 33) SIFT_TEST_SQL(sift_test_agg_check, 34) SIFT_TEST_SQL(sift_test_agg_card, 35)

#else
typedef int sift_agg_exec_pg_test_nonempty;
#endif
