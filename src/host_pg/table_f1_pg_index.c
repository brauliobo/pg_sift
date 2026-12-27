#include "postgres.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/api/rel.h"
#include "col/f1/am.h"
#include "col/f1/src_wide.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/f1/lane.h"
#include "core/f1/store/int.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/maint.h"
#include "core/maint/vacuum.h"
#include "core/parbuild.h"
#include "core/reads.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xlog.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/cost.h"
#include "table/f1/reader.h"
#include "table/f1/scan_int.h"

static bool
index_values(IndexInfo *info, EState *estate, ExprContext *context, TupleTableSlot *slot, Datum *values,
             bool *nulls)
{
	MemoryContextReset(context->ecxt_per_tuple_memory);
	if (info->ii_PredicateState && !ExecQual(info->ii_PredicateState, context))
		return false;
	FormIndexDatum(info, slot, estate, values, nulls);
	return true;
}
static void
validate_entry(Relation heap, Relation index, IndexInfo *info, EState *estate, ExprContext *context,
               TupleTableSlot *slot, ValidateIndexState *state, ItemPointer tid)
{
	Datum values[INDEX_MAX_KEYS];
	bool nulls[INDEX_MAX_KEYS];
	if (!index_values(info, estate, context, slot, values, nulls))
		return;
	index_insert(index, values, nulls, tid, heap, info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false,
	             info);
	state->tups_inserted++;
}

extern SiftStatus sift_table_pg_build_callback(Relation in_relation, IndexInfo *in_info, EState *estate,
                                               ExprContext *exprcontext, TupleTableSlot *in_slot,
                                               IndexBuildCallback indexbuildcallback, void *in_arg,
                                               uint64 in_amount, bool in_bool, SiftErrBuf *err);

SiftStatus
sift_table_pg_build_callback(Relation in_relation, IndexInfo *in_info, EState *estate,
                             ExprContext *exprcontext, TupleTableSlot *in_slot,
                             IndexBuildCallback indexbuildcallback, void *in_arg, uint64 in_amount,
                             bool in_bool, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ItemPointerData tid;
		Datum values[INDEX_MAX_KEYS];
		bool nulls[INDEX_MAX_KEYS];
		sift_key_to_tid(in_amount, &tid);
		if (index_values(in_info, estate, exprcontext, in_slot, values, nulls))
			indexbuildcallback(in_relation, &tid, values, nulls, in_bool, in_arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_end_executor(Snapshot in_snapshot, TupleTableSlot *in_slot, EState *estate,
                                             IndexInfo *in_info, bool in_bool, SiftErrBuf *err);

SiftStatus
sift_table_pg_end_executor(Snapshot in_snapshot, TupleTableSlot *in_slot, EState *estate, IndexInfo *in_info,
                           bool in_bool, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (in_bool)
			UnregisterSnapshot(in_snapshot);
		ExecDropSingleTupleTableSlot(in_slot);
		FreeExecutorState(estate);
		(in_info)->ii_ExpressionsState = NIL;
		(in_info)->ii_PredicateState = NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_prepare_executor(Relation in_relation, IndexInfo *in_info,
                                                 EState **out_estate, ExprContext **out_context,
                                                 TupleTableSlot **out_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_prepare_executor(Relation in_relation, IndexInfo *in_info, EState **out_estate,
                               ExprContext **out_context, TupleTableSlot **out_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		EState *es = CreateExecutorState();
		ExprContext *ec = GetPerTupleExprContext(es);
		TupleTableSlot *sl = table_slot_create(in_relation, NULL);
		ec->ecxt_scantuple = sl;
		(in_info)->ii_PredicateState = ExecPrepareQual((in_info)->ii_Predicate, es);
		*out_estate = es;
		*out_context = ec;
		*out_slot = sl;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_validate_version(Relation in_relation, Relation in_relation2,
                                                 IndexInfo *in_info, EState *estate, ExprContext *exprcontext,
                                                 TupleTableSlot *in_slot, Snapshot in_snapshot,
                                                 ValidateIndexState *validateindexstate, int64 in_amount,
                                                 int64 in_amount2, SiftErrBuf *err);

SiftStatus
sift_table_pg_validate_version(Relation in_relation, Relation in_relation2, IndexInfo *in_info,
                               EState *estate, ExprContext *exprcontext, TupleTableSlot *in_slot,
                               Snapshot in_snapshot, ValidateIndexState *validateindexstate, int64 in_amount,
                               int64 in_amount2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ItemPointerData tid, own;
		itemptr_decode(&tid, in_amount);
		itemptr_decode(&own, in_amount2);
		if (table_tuple_fetch_row_version(in_relation, &own, in_snapshot, in_slot))
			validate_entry(in_relation, in_relation2, in_info, estate, exprcontext, in_slot,
			               validateindexstate, &tid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_validate_tuple(Relation in_relation, Relation in_relation2,
                                               IndexInfo *in_info, EState *estate, ExprContext *exprcontext,
                                               TupleTableSlot *in_slot,
                                               ValidateIndexState *validateindexstate, uint64 in_amount,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_validate_tuple(Relation in_relation, Relation in_relation2, IndexInfo *in_info, EState *estate,
                             ExprContext *exprcontext, TupleTableSlot *in_slot,
                             ValidateIndexState *validateindexstate, uint64 in_amount, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ItemPointerData tid;
		sift_key_to_tid(in_amount, &tid);
		validate_entry(in_relation, in_relation2, in_info, estate, exprcontext, in_slot, validateindexstate,
		               &tid);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_index_attrs(IndexInfo *in_info, Bitmapset **out_attrs, SiftErrBuf *err);

SiftStatus
sift_table_pg_index_attrs(IndexInfo *in_info, Bitmapset **out_attrs, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexInfo *ii = in_info;
		Bitmapset *attrs = NULL;
		for (int i = 0; i < ii->ii_NumIndexAttrs; i++)
		{
			if (ii->ii_IndexAttrNumbers[i] != 0)
				attrs =
				    bms_add_member(attrs, ii->ii_IndexAttrNumbers[i] - FirstLowInvalidHeapAttributeNumber);
		}
		pull_varattnos((Node *)ii->ii_Expressions, 1, &attrs);
		pull_varattnos((Node *)ii->ii_Predicate, 1, &attrs);
		*out_attrs = attrs;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_vacuum_indexes(Relation in_relation, int *out_count, Relation **out_indexes,
                                               IndexBulkDeleteResult ***out_stats, SiftErrBuf *err);

SiftStatus
sift_table_pg_vacuum_indexes(Relation in_relation, int *out_count, Relation **out_indexes,
                             IndexBulkDeleteResult ***out_stats, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int ni = 0;
		Relation *ir = NULL;
		vac_open_indexes(in_relation, RowExclusiveLock, &ni, &ir);
		*out_count = ni;
		*out_indexes = ir;
		*out_stats = palloc0(Max(ni, 1) * sizeof(IndexBulkDeleteResult *));
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_bulk_delete(Relation in_relation, Relation *in_relation2,
                                            IndexBulkDeleteResult **indexbulkdeleteresult,
                                            BufferAccessStrategy bufferaccessstrategy,
                                            IndexBulkDeleteCallback indexbulkdeletecallback, void *in_arg,
                                            int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_bulk_delete(Relation in_relation, Relation *in_relation2,
                          IndexBulkDeleteResult **indexbulkdeleteresult,
                          BufferAccessStrategy bufferaccessstrategy,
                          IndexBulkDeleteCallback indexbulkdeletecallback, void *in_arg, int in_number,
                          SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation, *ir = in_relation2;
		IndexBulkDeleteResult **is = indexbulkdeleteresult;
		double nt = rel->rd_rel->reltuples;
		for (int i = 0; i < in_number; i++)
		{
			IndexVacuumInfo iv = {.index = ir[i],
			                      .heaprel = rel,
			                      .estimated_count = true,
			                      .message_level = DEBUG2,
			                      .num_heap_tuples = nt,
			                      .strategy = bufferaccessstrategy};
			is[i] = index_bulk_delete(&iv, is[i], indexbulkdeletecallback, in_arg);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_cleanup_indexes(Relation in_relation, Relation *in_relation2,
                                                IndexBulkDeleteResult **indexbulkdeleteresult,
                                                BufferAccessStrategy bufferaccessstrategy, double in_count,
                                                int in_number, SiftErrBuf *err);

SiftStatus
sift_table_pg_cleanup_indexes(Relation in_relation, Relation *in_relation2,
                              IndexBulkDeleteResult **indexbulkdeleteresult,
                              BufferAccessStrategy bufferaccessstrategy, double in_count, int in_number,
                              SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation, *ir = in_relation2;
		IndexBulkDeleteResult **is = indexbulkdeleteresult;
		double nt = in_count;
		for (int i = 0; i < in_number; i++)
		{
			IndexVacuumInfo iv = {.index = ir[i],
			                      .heaprel = rel,
			                      .estimated_count = false,
			                      .message_level = DEBUG2,
			                      .num_heap_tuples = nt,
			                      .strategy = bufferaccessstrategy};
			IndexBulkDeleteResult *res = index_vacuum_cleanup(&iv, is[i]);
			if (res)
				pfree(res);
		}

		vac_close_indexes(in_number, ir, NoLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_vacuum_cutoffs(Relation in_relation, VacuumParams *vacuumparams,
                                               TransactionId *out_xmin, MultiXactId *out_oldest,
                                               bool *out_aggressive, bool *out_truncate, int *out_level,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_vacuum_cutoffs(Relation in_relation, VacuumParams *vacuumparams, TransactionId *out_xmin,
                             MultiXactId *out_oldest, bool *out_aggressive, bool *out_truncate,
                             int *out_level, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		VacuumParams *vp = vacuumparams;
		struct VacuumCutoffs c;
		*out_aggressive = vacuum_get_cutoffs(in_relation, vp, &c);
		*out_oldest = c.OldestMxact;
		*out_truncate = vp->truncate == VACOPTVALUE_ENABLED;
		*out_level = (vp->options & VACOPT_VERBOSE) ? INFO : DEBUG2;
		*out_xmin = c.OldestXmin;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_vacuum_relation(Relation in_relation, bool in_bool, SiftErrBuf *err);

SiftStatus
sift_table_pg_vacuum_relation(Relation in_relation, bool in_bool, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		struct VacuumParams vp = {.freeze_min_age = -1,
		                          .freeze_table_age = -1,
		                          .multixact_freeze_min_age = -1,
		                          .multixact_freeze_table_age = -1,
		                          .SIFT_VACPARAM_LOG_MIN_DURATION = -1,
		                          .index_cleanup = VACOPTVALUE_ENABLED,
		                          .truncate = in_bool ? VACOPTVALUE_ENABLED : VACOPTVALUE_DISABLED};
		sift_tbl_relation_vacuum(in_relation, &vp, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_reloptions(Oid in_oid, List **out_options, SiftErrBuf *err);

SiftStatus
sift_table_pg_reloptions(Oid in_oid, List **out_options, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(in_oid));
		*out_options = NULL;
		if (HeapTupleIsValid(tup))
		{
			bool nl;
			Datum opts = SysCacheGetAttr(RELOID, tup, Anum_pg_class_reloptions, &nl);
			if (!nl)
				*out_options = untransformRelOptions(opts);
			ReleaseSysCache(tup);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_cluster_sort(Relation in_relation, Relation in_relation2,
                                             Tuplesortstate **out_sort, SiftErrBuf *err);

SiftStatus
sift_table_pg_cluster_sort(Relation in_relation, Relation in_relation2, Tuplesortstate **out_sort,
                           SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int wm = (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		*out_sort =
		    tuplesort_begin_cluster(RelationGetDescr(in_relation), in_relation2, wm, NULL, TUPLESORT_NONE);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_begin_scan(Relation in_relation, Snapshot in_snapshot, bool in_bool,
                                           TableScanDesc *out_scan, SiftErrBuf *err);

SiftStatus
sift_table_pg_begin_scan(Relation in_relation, Snapshot in_snapshot, bool in_bool, TableScanDesc *out_scan,
                         SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_scan = sift_table_beginscan(in_relation, in_bool ? in_snapshot : SnapshotAny, 0, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_put_tuple(Tuplesortstate *in_sort, HeapTuple in_tuple, SiftErrBuf *err);

SiftStatus
sift_table_pg_put_tuple(Tuplesortstate *in_sort, HeapTuple in_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		tuplesort_putheaptuple(in_sort, in_tuple);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_finish_scan(TableScanDesc in_scan, Tuplesortstate *in_sort, SiftErrBuf *err);

SiftStatus
sift_table_pg_finish_scan(TableScanDesc in_scan, Tuplesortstate *in_sort, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		table_endscan(in_scan);
		if (in_sort)
			tuplesort_performsort(in_sort);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_get_tuple(Tuplesortstate *in_sort, HeapTuple *out_tuple, SiftErrBuf *err);

SiftStatus
sift_table_pg_get_tuple(Tuplesortstate *in_sort, HeapTuple *out_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_tuple = tuplesort_getheaptuple(in_sort, true);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_end_sort(Tuplesortstate *in_sort, SiftErrBuf *err);

SiftStatus
sift_table_pg_end_sort(Tuplesortstate *in_sort, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		tuplesort_end(in_sort);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_begin_index_scan(Relation in_relation, Relation in_relation2,
                                                 IndexScanDesc *out_scan, SiftErrBuf *err);

SiftStatus
sift_table_pg_begin_index_scan(Relation in_relation, Relation in_relation2, IndexScanDesc *out_scan,
                               SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		IndexScanDesc is = sift_index_beginscan(in_relation, in_relation2, SnapshotAny, 0);
		index_rescan(is, NULL, 0, NULL, 0);
		*out_scan = is;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_next_tid(IndexScanDesc indexscandesc, bool *out_ok, uint64 *out_key,
                                         SiftErrBuf *err);

SiftStatus
sift_table_pg_next_tid(IndexScanDesc indexscandesc, bool *out_ok, uint64 *out_key, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		ItemPointer t = index_getnext_tid(indexscandesc, ForwardScanDirection);
		*out_key = t ? sift_key_from_tid(t) : 0;
		*out_ok = t != NULL;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_end_index_scan(IndexScanDesc indexscandesc, SiftErrBuf *err);

SiftStatus
sift_table_pg_end_index_scan(IndexScanDesc indexscandesc, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		index_endscan(indexscandesc);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_heap_sort(TupleDesc in_descriptor, AttrNumber *attrnumber, Oid *in_oid,
                                          Oid *in_oid2, int in_number, Tuplesortstate **out_sort,
                                          TupleTableSlot **out_slot, SiftErrBuf *err);

SiftStatus
sift_table_pg_heap_sort(TupleDesc in_descriptor, AttrNumber *attrnumber, Oid *in_oid, Oid *in_oid2,
                        int in_number, Tuplesortstate **out_sort, TupleTableSlot **out_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int wm = (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		TupleDesc td = in_descriptor;
		bool nf[SIFT_TBL_KEY_MAX] = {false};
		*out_sort =
		    tuplesort_begin_heap(td, in_number, attrnumber, in_oid, in_oid2, nf, wm, NULL, TUPLESORT_NONE);
		*out_slot = MakeSingleTupleTableSlot(td, &TTSOpsHeapTuple);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_put_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, HeapTuple in_tuple,
                                         SiftErrBuf *err);

SiftStatus
sift_table_pg_put_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, HeapTuple in_tuple, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		if (in_tuple)
			ExecForceStoreHeapTuple(in_tuple, in_slot, false);
		tuplesort_puttupleslot(in_sort, in_slot);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_minimal_slot(TupleDesc in_descriptor, TupleTableSlot **out_slot,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_minimal_slot(TupleDesc in_descriptor, TupleTableSlot **out_slot, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_slot = MakeSingleTupleTableSlot(in_descriptor, &TTSOpsMinimalTuple);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_get_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok,
                                         HeapTuple *out_tuple, bool *out_owned, SiftErrBuf *err);

SiftStatus
sift_table_pg_get_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok, HeapTuple *out_tuple,
                       bool *out_owned, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		bool ok = tuplesort_gettupleslot(in_sort, true, false, in_slot, NULL), sf = false;
		*out_tuple = ok ? ExecFetchSlotHeapTuple(in_slot, false, &sf) : NULL;
		*out_owned = sf;
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_validation_next(ValidateIndexState *validateindexstate, bool *out_ok,
                                                uint64 *out_key, SiftErrBuf *err);

SiftStatus
sift_table_pg_validation_next(ValidateIndexState *validateindexstate, bool *out_ok, uint64 *out_key,
                              SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Datum d = 0;
		bool nl = false, ok = tuplesort_getdatum((validateindexstate)->tuplesort, true, false, &d, &nl, NULL);
		*out_key = (uint64)DatumGetInt64(d);
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_root_sort(Relation in_relation, Snapshot in_snapshot,
                                          Tuplesortstate **out_sort, TupleTableSlot **out_input,
                                          TupleTableSlot **out_output, TableScanDesc *out_scan,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_root_sort(Relation in_relation, Snapshot in_snapshot, Tuplesortstate **out_sort,
                        TupleTableSlot **out_input, TupleTableSlot **out_output, TableScanDesc *out_scan,
                        SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		int wm = (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		Relation trel = in_relation;
		Snapshot tsnap = in_snapshot;
		TupleDesc d = CreateTemplateTupleDesc(2);
		AttrNumber sc = 1;
		Oid sop = Int8LessOperator, coll = InvalidOid;
		bool nf = false;
		TupleDescInitEntry(d, 1, "root", INT8OID, -1, 0);
		TupleDescInitEntry(d, 2, "own", INT8OID, -1, 0);
		sift_tupdesc_finalize(d);
		*out_sort = tuplesort_begin_heap(d, 1, &sc, &sop, &coll, &nf, wm, NULL, TUPLESORT_NONE);
		*out_input = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
		*out_output = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
		*out_scan = sift_table_beginscan(trel, tsnap, 0, NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_next_slot(TableScanDesc in_scan, TupleTableSlot *in_slot, bool *out_value,
                                          SiftErrBuf *err);

SiftStatus
sift_table_pg_next_slot(TableScanDesc in_scan, TupleTableSlot *in_slot, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		bool ok = table_scan_getnextslot(in_scan, ForwardScanDirection, in_slot);
		CHECK_FOR_INTERRUPTS();
		*out_value = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_next_root(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok,
                                          int64 *out_root, int64 *out_own, SiftErrBuf *err);

SiftStatus
sift_table_pg_next_root(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok, int64 *out_root,
                        int64 *out_own, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		TupleTableSlot *rows = in_slot;
		bool ok = tuplesort_gettupleslot(in_sort, true, false, rows, NULL), nl;
		CHECK_FOR_INTERRUPTS();
		if (ok)
		{
			*out_root = DatumGetInt64(slot_getattr(rows, 1, &nl));
			*out_own = DatumGetInt64(slot_getattr(rows, 2, &nl));
		}
		*out_ok = ok;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_end_bitmap(TableScanDesc in_scan, SiftErrBuf *err);

SiftStatus
sift_table_pg_end_bitmap(TableScanDesc in_scan, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_end_bitmap_scan(in_scan);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_init_parallel(SiftTblParallel *tblparallel, Relation in_relation);

void
sift_table_pg_init_parallel(SiftTblParallel *tblparallel, Relation in_relation)
{
	SiftTblParallel *par = tblparallel;
	sift_set_phs_rel((ParallelTableScanDesc)tblparallel, in_relation);
	par->base.phs_syncscan = false;
	par->base.phs_snapshot_any = false;
	par->base.phs_snapshot_off = 0;
}

extern SiftStatus sift_table_pg_sample_block(SampleScanState *samplescanstate, BlockNumber in_block,
                                             uint32 in_number, BlockNumber *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_sample_block(SampleScanState *samplescanstate, BlockNumber in_block, uint32 in_number,
                           BlockNumber *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		SampleScanState *ss = samplescanstate;
		*out_value = ss->tsmroutine->NextSampleBlock ? ss->tsmroutine->NextSampleBlock(ss, in_block)
		                                             : (in_number == InvalidBlockNumber ? 0 : in_number + 1);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_sample_tuple(SampleScanState *samplescanstate, BlockNumber in_block,
                                             OffsetNumber offsetnumber, OffsetNumber *out_value,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_sample_tuple(SampleScanState *samplescanstate, BlockNumber in_block, OffsetNumber offsetnumber,
                           OffsetNumber *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = (samplescanstate)->tsmroutine->NextSampleTuple(samplescanstate, in_block, offsetnumber);
	}
	SIFT_HOST_CATCH();
	return status;
}
