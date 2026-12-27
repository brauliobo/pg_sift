#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/partition.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_trigger.h"
#include "common/hashfn.h"
#include "nodes/parsenodes.h"
#include "parser/parsetree.h"
#include "storage/lwlock.h"
#include "storage/procarray.h"
#include "tcop/pquery.h"
#include "utils/array.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/am/ffi.h"
#include "col/col.h"
#include "col/ffi.h"
#include "col/f1/conn/conn.h"
#include "col/f1/store_ops.h"
#include "col/hll.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/sift.h"
#include "table/ffi.h"
#include "table/f1/ffi.h"

static inline const char *
sift_hll_spec_parse(const char *opt, const SiftColSchema *s, const char *const *names, bool *leaf)
{
	return sift_cpagg_leaf_list(opt, s, names, leaf, sift_hll_leaf_ok, "not an int2, int4, int8, date, timestamp, timestamptz, text, varchar or uuid column");
}


SIFT_PG_LEAF(sift_root_pg_column, (int32 arg_i320, void **arg_p1, int32 *arg_i322, void **arg_p0, void **arg_p2,
								   int32 arg_i323, int32 arg_i324, void **arg_p4, void *arg_p3, uint32 *arg_u320,
								   uint64 *arg_u640, uint64 *arg_u641, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0 || k == 1)
	{
		SiftColRel *rel = (*arg_p1);
		if (k == 0)
		{
			rel->f1 = palloc0(sizeof(SiftColF1Rel));
			(*arg_i322) = sift_conn_leaves((*arg_p0), (*arg_p2), arg_i323, arg_i324, rel->f1->conn_found, &rel->f1->nconn);
		}
		else
		{
			rel->f1->policy = palloc(rel->schema->ncols * sizeof(SiftCcPolicy));
			sift_col_parse_compression((*arg_p0), (*arg_p2), rel->schema->ncols, rel->f1->policy);
		}
	}
	else if (k == 2)
		(*arg_p4) = (void *) sift_hll_spec_parse((*arg_p0), (*arg_p1), (*arg_p2), arg_p3);
	else if (k == 3)
	{
		const char *p = (*arg_p0);
		(*arg_p1) = sift_ident_take(&p, ",");
		(*arg_p0) = (void *) p;
	}
	else if (k == 4 || k == 5)
		(k == 4 ? (sift_col_alter_reconcile((*arg_p0)), sift_list_lookup_format1((*arg_p0))) : sift_conn_route_check_parents((*arg_p0), (*arg_p1), SIFT_FORMAT_MAJOR));
	else if (k == 6)
	{
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
		*m = *sift_col_index_defs((*arg_p0));
		m->cols = sift_col_rel_private((*arg_p0), CurrentMemoryContext)->meta.cols;
		(*arg_p1) = m;
		(*arg_p2) = &m->stats;
		(*arg_u320) = m->heapoid;
	}
	else if (k == 7)
	{
		SiftColIndexStats *ms = (*arg_p2);
		BlockNumber rp = RelationGetNumberOfBlocks((*arg_p0));
		BlockNumber vis = 0;
		BlockNumber cln = 0;
		ms->heap_pages = rp;
		sift_vis_count((*arg_p0), rp, &vis, &cln);
		ms->allvisible_frac = rp > 0 ? (double) vis / rp : 0;
		ms->clean_frac = rp > 0 ? (double) cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
	}
	else
		sift_cwbuf_summary((*arg_p0), (*arg_p1), &(*arg_u640), &(*arg_u641));
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_command, (int32 arg_i320, uint32 *arg_u320, bool *arg_b0, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k < 5)
		(*arg_u320) = k == 0   ? GetCurrentCommandId(true)
					  : k == 1 ? GetCurrentTransactionId()
					  : k == 2 ? GetCurrentSubTransactionId()
					  : k == 3 ? ReadNextTransactionId()
							   : GetOldestNonRemovableTransactionId(NULL);
	else
		(*arg_b0) = TransactionIdIsCurrentTransactionId((*arg_u320));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_query, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4, bool *arg_b0, bool *arg_b1, uint32 *arg_u320, int32 *arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		QueryDesc  *qd = arg_p0;
		PlannedStmt *ps = qd->plannedstmt;
		(*arg_p1) = qd->estate;
		(*arg_p2) = ps->planTree;
		(*arg_p3) = ps->subplans;
		(*arg_p4) = ps;
		(*arg_b0) = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
		(*arg_b1) = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	}
	else if (k == 1)
	{
		ModifyTable *mt = (arg_p0 != NULL && IsA(arg_p0, ModifyTable)) ? (ModifyTable *) arg_p0 : NULL;
		(*arg_b0) = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
		(*arg_b1) = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
		(*arg_u320) = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *) (*arg_p1))->rtable)->relid : InvalidOid;
	}
	else if (k == 2)
	{
		PlannedStmt *ps = arg_p0;
		int			n = sift_result_rel_count(ps);
		Oid		   *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
		int			i = 0;
		if (n > 0)
			sift_result_rel_collect(ps, arr, i);
		(*arg_p1) = arr;
		(*arg_i322) = n;
	}
	else if (k == 3)
	{
		(*arg_b0) = IsTransactionState() && ActivePortal != NULL;
		(*arg_b1) = (*arg_b0) && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
		(*arg_u320) = InvalidOid;
		if ((*arg_b1))
		{
			PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
			if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *) ps->utilityStmt)->is_from)
				(*arg_u320) = RangeVarGetRelid(((CopyStmt *) ps->utilityStmt)->relation, NoLock, true);
		}
	}
	else
	{
		Relation	tr = NULL;
		SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, (*arg_u320), &tr);
		HeapTuple	tp;
		bool		found = false;
		while (!found && HeapTupleIsValid(tp = systable_getnext(sc)))
		{
			int16		t = ((Form_pg_trigger) GETSTRUCT(tp))->tgtype;
			found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
		}
		systable_endscan(sc);
		table_close(tr, AccessShareLock);
		(*arg_b0) = found;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_owner, (int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, bool *arg_b0, bool arg_b1, uint64 arg_u640, void **arg_p2, void **arg_p3, void **arg_p4, int32 arg_i322, int64 arg_i641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	ResourceOwner saved = CurrentResourceOwner;
	if (arg_p0 != NULL)
		CurrentResourceOwner = arg_p0;
	if (k == 0)
		(*arg_p1) = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
	else if (k == 1)
		tuplesort_putdatum((*arg_p1), Int64GetDatum((*arg_i640)), false);
	else if (k == 2)
		((*arg_b0) ? tuplesort_rescan : arg_b1 ? tuplesort_end : tuplesort_performsort)((*arg_p1));
	else if (k == 3)
	{
		Datum		d = 0;
		bool		isn = false;
		(*arg_b0) = tuplesort_getdatum((*arg_p1), true, false, &d, &isn, NULL);
		(*arg_i640) = DatumGetInt64(d);
	}
	else if (k == 4)
	{
		AttrNumber	att[] = {1, 2, 3};
		Oid			ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator};
		Oid			coll[] = {InvalidOid, InvalidOid, InvalidOid};
		bool		nf[] = {false, false, false};
		Oid			tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
		TupleDesc	desc = CreateTemplateTupleDesc(4);
		bytea	   *img = palloc(VARHDRSZ + (Size) arg_u640);
		for (int i = 0; i < 4; i++)
			TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
		sift_tupdesc_finalize(desc);
		SET_VARSIZE(img, VARHDRSZ + (Size) arg_u640);
		(*arg_p2) = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		(*arg_p3) = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
		(*arg_p4) = img;
		(*arg_p1) = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, (*arg_b0) ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
	}
	else if (k == 5)
	{
		TupleTableSlot *put = (*arg_p2);
		memcpy(VARDATA((bytea *) (*arg_p3)), (*arg_p4), (Size) arg_u640);
		ExecClearTuple(put);
		put->tts_values[0] = Int64GetDatum((*arg_i640));
		put->tts_values[1] = Int32GetDatum(arg_i322);
		put->tts_values[2] = Int64GetDatum(arg_i641);
		put->tts_values[3] = PointerGetDatum((*arg_p3));
		memset(put->tts_isnull, false, 4);
		ExecStoreVirtualTuple(put);
		tuplesort_puttupleslot((*arg_p1), put);
	}
	else
	{
		bool		isn = false;
		(*arg_b0) = tuplesort_gettupleslot((*arg_p1), true, false, (*arg_p2), NULL);
		if ((*arg_b0))
			memcpy((*arg_p3), VARDATA_ANY(DatumGetByteaPP(slot_getattr((*arg_p2), 4, &isn))), (Size) arg_u640);
	}
	CurrentResourceOwner = saved;
} SIFT_PG_END
