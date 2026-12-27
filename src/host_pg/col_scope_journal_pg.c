#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "postgres.h"
#include "pgstat.h"
#include "utils/backend_status.h"
#include "host_pg/col_f1_rs.h"
#include "catalog/pg_description.h"
#include "catalog/pg_operator_d.h"
#include "col/am/conn_route.h"
#include "col/scope/journal_fill.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/progress.h"
#include "commands/tablecmds.h"
#include "core/parbuild.h"
#include "core/test_phase.h"
#include "parser/parse_utilcmd.h"
#include "storage/proc.h"
#include "utils/lsyscache.h"
#include "utils/tuplesort.h"

#define JOURNAL_QUEUE_BYTES (64 * 1024)
#define JOURNAL_LABEL "sift_journal"
#define JOURNAL_COMMENT                                                                            \
	"Journal of the pairs of \"%s\" (%s, %s), made by CREATE INDEX of a scope index and managed "  \
	"by sift: it records the pairs that change, and goes with the last scope index that uses it."

PGDLLEXPORT void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc);
static bool pending_hooked;
typedef struct JournalIndex
{
	Relation rel;
	IndexInfo *info;
	Tuplesortstate *tids;
	AttrNumber lanes[2];
	int64 next;
	bool present[MaxHeapTuplesPerPage];
} JournalIndex;
typedef struct JournalScan
{
	SiftParCommon common;
	BlockNumber blocks;
	int workers, nattrs;
	AttrNumber attrs[FLEXIBLE_ARRAY_MEMBER];
} JournalScan;
typedef struct JournalFill
{
	Relation heap;
	JournalIndex *indexes;
	int nindexes;
	BlockNumber page;
} JournalFill;
typedef struct PendingJournal
{
	Oid index;
	MemoryContextCallback gone;
} PendingJournal;
typedef struct JournalProgress
{
	ProgressCommandType command;
	Oid target;
	int64 params[PGSTAT_NUM_PROGRESS_PARAM];
} JournalProgress;
typedef struct JournalPhase
{
	const char *what;
	Oid journal;
} JournalPhase;
typedef bool (*JournalRow)(TupleTableSlot *slot, void *arg);

static void
journal_gone(void *arg)
{
	sift_rs_f2b_pending_journal_forget(((PendingJournal *) arg)->index);
}

static void
journal_subxact(SubXactEvent ev, SubTransactionId sub, SubTransactionId par, void *arg)
{
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_pending_journal_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, par);
}

static JournalProgress
jprog_save(void)
{
	JournalProgress s = {0};
	if (MyBEEntry)
	{
		s.command = MyBEEntry->st_progress_command;
		s.target = MyBEEntry->st_progress_command_target;
		memcpy(s.params, MyBEEntry->st_progress_param, sizeof(s.params));
	}
	return s;
}

static void
jprog_restore(const JournalProgress *s)
{
	int p[PGSTAT_NUM_PROGRESS_PARAM];
	if (s->command == PROGRESS_COMMAND_INVALID)
		return;
	for (int i = 0; i < PGSTAT_NUM_PROGRESS_PARAM; i++)
		p[i] = i;
	pgstat_progress_start_command(s->command, s->target);
	pgstat_progress_update_multi_param(PGSTAT_NUM_PROGRESS_PARAM, p, s->params);
}

static void
jphase_ctx(void *arg)
{
	const JournalPhase *p = arg;
	char *nm = OidIsValid(p->journal) ? sift_errctx_name(p->journal) : NULL;
	if (nm)
	{
		errcontext("scope journal \"%s\": %s", nm, p->what);
		pfree(nm);
	}
	else
		errcontext("scope journals: %s", p->what);
}

static bool
collect_tid(ItemPointer tid, void *arg)
{
	tuplesort_putdatum(arg, Int64GetDatum(itemptr_encode(tid)), false);
	return false;
}

static bool
fill_row(TupleTableSlot *slot, void *arg)
{
	JournalFill *fill = arg;
	ItemPointerData tid;
	bool nl;
	CHECK_FOR_INTERRUPTS();
	itemptr_decode(&tid, DatumGetInt64(slot_getattr(slot, 1, &nl)));
	BlockNumber page = ItemPointerGetBlockNumber(&tid);
	OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
	for (int i = 0; i < fill->nindexes; i++)
	{
		JournalIndex *j = &fill->indexes[i];
		Datum vals[2];
		bool nls[2];
		if (fill->page != page)
		{
			memset(j->present, 0, sizeof(j->present));
			while (j->next != PG_INT64_MAX)
			{
				ItemPointerData xt;
				Datum xv;
				if (j->next != 0)
				{
					itemptr_decode(&xt, j->next);
					if (ItemPointerGetBlockNumber(&xt) > page)
						break;
					if (ItemPointerGetBlockNumber(&xt) == page)
						j->present[ItemPointerGetOffsetNumber(&xt) - 1] = true;
				}
				j->next = tuplesort_getdatum(j->tids, true, false, &xv, &nl, NULL)
				              ? DatumGetInt64(xv)
				              : PG_INT64_MAX;
			}
		}
		if (!j->present[off - 1])
		{
			vals[0] = slot_getattr(slot, j->lanes[0], &nls[0]);
			vals[1] = slot_getattr(slot, j->lanes[1], &nls[1]);
			index_insert(j->rel, vals, nls, &tid, fill->heap, UNIQUE_CHECK_NO, false, j->info);
			j->present[off - 1] = true;
		}
	}
	if (fill->page != page)
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, page);
	fill->page = page;
	return true;
}

static TupleDesc
row_desc(Relation heap, const JournalScan *plan)
{
	TupleDesc desc = CreateTemplateTupleDesc(plan->nattrs + 1);
	TupleDescInitEntry(desc, 1, NULL, INT8OID, -1, 0);
	for (int i = 0; i < plan->nattrs; i++)
		TupleDescInitEntry(desc, i + 2, NULL,
		                   TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->atttypid,
		                   TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->atttypmod,
		                   TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1)->attndims);
	sift_tupdesc_finalize(desc);
	return desc;
}

static uint64
scan_journal_rows(Relation heap, Snapshot snap, const JournalScan *plan, BlockNumber first,
                  BlockNumber end, JournalRow consume, void *arg)
{
	TableScanDesc scan = table_beginscan_strat(heap, snap, 0, NULL, true, false);
	TupleTableSlot *in = table_slot_create(heap, NULL),
	               *out = MakeSingleTupleTableSlot(row_desc(heap, plan), &TTSOpsVirtual);
	TupleDesc desc = out->tts_tupleDescriptor;
	BlockNumber root_page = InvalidBlockNumber;
	OffsetNumber roots[MaxHeapTuplesPerPage];
	uint64 rows = 0;
	heap_setscanlimits(scan, first, end - first);
	while (table_scan_getnextslot(scan, ForwardScanDirection, in))
	{
		HeapTuple tuple = ExecFetchSlotHeapTuple(in, false, NULL);
		ItemPointerData root = tuple->t_self;
		CHECK_FOR_INTERRUPTS();
		rows++;
		if (HeapTupleIsHeapOnly(tuple))
		{
			BlockNumber page = ItemPointerGetBlockNumber(&root);
			OffsetNumber off = ItemPointerGetOffsetNumber(&root);
			if (root_page != page)
			{
				Buffer buf = ((HeapScanDesc) scan)->rs_cbuf;
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				heap_get_root_tuples(BufferGetPage(buf), roots);
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				root_page = page;
			}
			if (!OffsetNumberIsValid(roots[off - 1]))
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"",
				                              page, off, RelationGetRelationName(heap)));
			ItemPointerSetOffsetNumber(&root, roots[off - 1]);
		}
		ExecClearTuple(out);
		out->tts_values[0] = Int64GetDatum(itemptr_encode(&root));
		out->tts_isnull[0] = false;
		for (int i = 0; i < plan->nattrs; i++)
			out->tts_values[i + 1] = slot_getattr(in, plan->attrs[i], &out->tts_isnull[i + 1]);
		ExecStoreVirtualTuple(out);
		if (!consume(out, arg))
			break;
	}
	ExecDropSingleTupleTableSlot(out);
	FreeTupleDesc(desc);
	ExecDropSingleTupleTableSlot(in);
	table_endscan(scan);
	return rows;
}

static void *
queue_at(void *parts, int w)
{
	return (char *) parts + (Size) w * JOURNAL_QUEUE_BYTES;
}

static bool
send_row(TupleTableSlot *slot, void *arg)
{
	MinimalTuple t = ExecCopySlotMinimalTuple(slot);
	shm_mq_result st = shm_mq_send(arg, t->t_len, t, false, false);
	pfree(t);
	return st == SHM_MQ_SUCCESS;
}

void
sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	int id = ParallelWorkerNumber;
	sift_par_worker_begin(&w, toc);
	JournalScan *plan = w.shared;
	shm_mq *q = queue_at(w.parts, id);
	shm_mq_set_sender(q, MyProc);
	shm_mq_handle *h = shm_mq_attach(q, seg, NULL);
	scan_journal_rows(
	    w.heap, w.snapshot, plan, sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, id),
	    sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, id + 1), send_row, h);
	shm_mq_detach(h);
	sift_par_worker_end(&w);
}

void
sift_scope_journal_fill(Oid heapid, const List *journals, Snapshot snap)
{
	Relation heap = table_open(heapid, NoLock);
	Oid uid;
	int sec, nest;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope journal validation"),
	              parent = MemoryContextSwitchTo(cx);
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	sift_col_journal_validating = true;
	PG_TRY();
	{
		int n = list_length(journals), launched = 0;
		int32 nattrs = 0, workers = 0, work_kb = 0;
		JournalIndex *indexes = palloc0_array(JournalIndex, n);
		int16(*indkeys)[2] = palloc(sizeof(*indkeys) * Max(n, 1)),
		(*lanes)[2] = palloc(sizeof(*lanes) * Max(n, 1)),
		*attrs = palloc_array(int16, Max((Size) n * 2, (Size) 1));
		BlockNumber blocks = RelationGetNumberOfBlocks(heap), first = 0;
		uint64 rows = 0;
		foreach_oid(oid, journals)
		{
			int idx = foreach_current_index(oid);
			indexes[idx].rel = index_open(oid, RowExclusiveLock);
			indkeys[idx][0] = indexes[idx].rel->rd_index->indkey.values[0];
			indkeys[idx][1] = indexes[idx].rel->rd_index->indkey.values[1];
		}
		sift_rs_f2b_plan_journal_fill(
		    indkeys, (uint32) n, blocks,
		    !RelationUsesLocalBuffers(heap) && !IsInParallelMode() && !IsSubTransaction(),
		    max_parallel_workers, max_parallel_maintenance_workers, sift_mem_maint_kb(), attrs,
		    &nattrs, lanes, &workers, &work_kb);
		for (int i = 0; i < n; i++)
		{
			IndexVacuumInfo iv = {.index = indexes[i].rel,
			                      .heaprel = heap,
			                      .report_progress = true,
			                      .estimated_count = true,
			                      .message_level = DEBUG2,
			                      .num_heap_tuples = heap->rd_rel->reltuples};
			indexes[i].lanes[0] = lanes[i][0];
			indexes[i].lanes[1] = lanes[i][1];
			pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE,
			                             PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN);
			indexes[i].info = BuildIndexInfo(indexes[i].rel);
			indexes[i].info->ii_Concurrent = true;
			indexes[i].tids = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false,
			                                        work_kb, NULL, TUPLESORT_NONE);
			pfree(index_bulk_delete(&iv, NULL, collect_tid, indexes[i].tids));
			tuplesort_performsort(indexes[i].tids);
		}
		Size psz = offsetof(JournalScan, attrs) + mul_size(nattrs, sizeof(AttrNumber));
		JournalScan *plan = palloc0(psz);
		*plan = (JournalScan){.common = {RelationGetRelid(heap), linitial_oid(journals), true},
		                      .blocks = blocks,
		                      .workers = workers,
		                      .nattrs = nattrs};
		memcpy(plan->attrs, attrs, (Size) nattrs * sizeof(AttrNumber));
		JournalFill fill = {heap, indexes, n, InvalidBlockNumber};
		pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE,
		                             PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, blocks);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
		if (workers > 0)
		{
			SiftParLeader *ldr = sift_par_enter(false);
			Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_kb);
			TupleDesc desc = row_desc(heap, plan);
			TupleTableSlot *sl = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
			if (sift_par_setup(ldr, "sift_scope_journal_worker", workers, psz,
			                   mul_size(workers, JOURNAL_QUEUE_BYTES), snap))
			{
				memcpy(ldr->shared, plan, psz);
				for (int w = 0; w < workers; w++)
					shm_mq_set_receiver(shm_mq_create(queue_at(ldr->parts, w), JOURNAL_QUEUE_BYTES),
					                    MyProc);
				if (sift_par_launch(ldr, "scope journal validation", indexes[0].rel, workers, NULL))
				{
					PG_TRY();
					{
						launched = ldr->pcxt->nworkers_launched;
						for (int w = 0; w < launched; w++)
						{
							shm_mq_handle *h =
							    shm_mq_attach(queue_at(ldr->parts, w), ldr->pcxt->seg,
								              ldr->pcxt->worker[w].bgwhandle);
							Size nb;
							void *dt;
							while (shm_mq_receive(h, &nb, &dt, false) == SHM_MQ_SUCCESS)
							{
								ExecStoreMinimalTuple(memcpy(palloc(nb), dt, nb), sl, true);
								tuplestore_puttupleslot(ts, sl);
								rows++;
							}
							ExecClearTuple(sl);
							shm_mq_detach(h);
						}
						sift_par_wait(ldr);
					}
					PG_FINALLY();
					{
						sift_par_end(ldr);
					}
					PG_END_TRY();
				}
			}
			while (tuplestore_gettupleslot(ts, true, false, sl))
				(void) fill_row(sl, &fill);
			ExecDropSingleTupleTableSlot(sl);
			FreeTupleDesc(desc);
			tuplestore_end(ts);
			first = sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, launched);
		}
		if (first < blocks)
			rows += scan_journal_rows(heap, snap, plan, first, blocks, fill_row, &fill);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, blocks);
		elog(DEBUG1,
		     "sift scope journal validation: pairs_heap_scans=%d workers_launched=%d "
		     "rows_examined=" UINT64_FORMAT " journals=%d",
		     blocks != 0, launched, rows, n);
		for (int i = 0; i < n; i++)
		{
			tuplesort_end(indexes[i].tids);
			index_insert_cleanup(indexes[i].rel, indexes[i].info);
			index_close(indexes[i].rel, NoLock);
		}
	}
	PG_FINALLY();
	{
		sift_col_journal_validating = false;
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(parent);
	MemoryContextDelete(cx);
	table_close(heap, NoLock);
}

SiftStatus
sift_sc_comment(Oid index, char **out, SiftErrBuf *eb)
{
	CF_TRY(eb, *out = GetComment(index, RelationRelationId, 0));
}

SiftStatus
sift_sc_owner(Oid relid, bool *owner, SiftErrBuf *eb)
{
	CF_TRY(eb, *owner = object_ownercheck(RelationRelationId, relid, GetUserId()));
}

SiftStatus
sift_sc_journal_name(Relation rel, const char *member, const char *key, char **name, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		*name = ChooseRelationName(RelationGetRelationName(rel), psprintf("%s_%s", member, key),
		                           JOURNAL_LABEL, RelationGetNamespace(rel), false);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_create_journal(Relation rel, const char *m, const char *k, const char *sql, char *name,
                       bool empty, Oid *out, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Oid relid = RelationGetRelid(rel);
		IndexStmt *stmt = makeNode(IndexStmt);
		IndexElem *em = makeNode(IndexElem), *ek = makeNode(IndexElem);
		em->name = pstrdup(m);
		ek->name = pstrdup(k);
		stmt->idxname = name;
		stmt->relation = makeRangeVar(get_namespace_name(RelationGetNamespace(rel)),
		                              pstrdup(RelationGetRelationName(rel)), -1);
		stmt->accessMethod = "sift_col";
		stmt->indexParams = list_make2(em, ek);
		stmt->options = list_make2(makeDefElem("track_changes", (Node *) makeString("ctid"), -1),
		                           makeDefElem("connect", (Node *) makeString("off"), -1));
		stmt = transformIndexStmt(relid, stmt, sql);
		JournalProgress prog = jprog_save();
		ObjectAddress addr;
		sift_col_journal_empty = empty;
		sift_new_format_journal = true;
		PG_TRY();
		{
			addr = sift_create_index(relid, stmt);
		}
		PG_FINALLY();
		{
			sift_col_journal_empty = sift_new_format_journal = false;
		}
		PG_END_TRY();
		jprog_restore(&prog);
		CommandCounterIncrement();
		if (empty)
		{
			MemoryContext cx = PortalContext ? PortalContext : TopTransactionContext;
			PendingJournal *p = MemoryContextAlloc(cx, sizeof(PendingJournal));
			sift_index_set_state(addr.objectId, INDEX_DROP_CLEAR_VALID);
			CommandCounterIncrement();
			sift_xact_touch();
			if (!pending_hooked)
			{
				sift_subxact_callback(journal_subxact, NULL);
				pending_hooked = true;
			}
			*p = (PendingJournal){addr.objectId, {journal_gone, p, NULL}};
			sift_rs_f2b_pending_journal_add(addr.objectId, GetCurrentSubTransactionId());
			MemoryContextRegisterResetCallback(cx, &p->gone);
		}
		sift_col_track_made(addr.objectId);
		CreateComments(addr.objectId, RelationRelationId, 0,
		               psprintf(JOURNAL_COMMENT, RelationGetRelationName(rel), m, k));
		*out = addr.objectId;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_managed_journals(Oid **journals, int *count, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		Relation drel = table_open(DescriptionRelationId, AccessShareLock);
		ScanKeyData key[2];
		int n = 0, cap = 0;
		Oid *arr = NULL;
		ScanKeyInit(&key[0], Anum_pg_description_classoid, BTEqualStrategyNumber, F_OIDEQ,
		            ObjectIdGetDatum(RelationRelationId));
		ScanKeyInit(&key[1], Anum_pg_description_objsubid, BTEqualStrategyNumber, F_INT4EQ,
		            Int32GetDatum(0));
		SysScanDesc scan = systable_beginscan(drel, InvalidOid, false, NULL, 2, key);
		HeapTuple tup;
		while (HeapTupleIsValid(tup = systable_getnext(scan)))
		{
			Form_pg_description d = (Form_pg_description) GETSTRUCT(tup);
			bool nl;
			Datum ds =
			    heap_getattr(tup, Anum_pg_description_description, RelationGetDescr(drel), &nl);
			if (!nl && sift_rs_f2b_managed_journal_comment(TextDatumGetCString(ds)) &&
			    get_rel_relkind(d->objoid) == RELKIND_INDEX)
			{
				if (n == cap)
					SIFT_REGROW(arr, (cap = Max(8, cap * 2)) * sizeof(Oid));
				arr[n++] = d->objoid;
			}
		}
		systable_endscan(scan);
		table_close(drel, AccessShareLock);
		*journals = arr;
		*count = n;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_journal_used(Oid index, bool *used, SiftErrBuf *eb)
{
	CF_TRY(eb, *used = sift_conn_children(index) != NIL || sift_scope_users(index) != NIL);
}

SiftStatus
sift_sc_validate_group(Oid heap, TransactionId *xmin, const Oid *journals, int count,
                       SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		List *group = NIL;
		for (int i = 0; i < count; i++)
			group = lappend_oid(group, journals[i]);
		JournalPhase phase = {"waiting for the writers of the table", linitial_oid(group)};
		ErrorContextCallback cb = {
		    .previous = error_context_stack, .callback = jphase_ctx, .arg = &phase};
		error_context_stack = &cb;
		PG_TRY();
		{
			LockRelationOid(heap, ShareUpdateExclusiveLock);
			sift_col_drain_writers(heap, ShareLock);
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL);
#endif
			phase.what = "filling";
			Snapshot snap = RegisterSnapshot(GetLatestSnapshot());
			JournalProgress prog = jprog_save();
			PushActiveSnapshot(snap);
			sift_scope_journal_fill(heap, group, snap);
			jprog_restore(&prog);
			PopActiveSnapshot();
			if (!TransactionIdIsValid(*xmin) || TransactionIdFollows(snap->xmin, *xmin))
				*xmin = snap->xmin;
			UnregisterSnapshot(snap);
		}
		PG_FINALLY();
		{
			error_context_stack = cb.previous;
		}
		PG_END_TRY();
		list_free(group);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_validate_finish(TransactionId xmin, const Oid *journals, int count, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		JournalPhase phase = {"waiting for the transactions with older snapshots", InvalidOid};
		ErrorContextCallback cb = {
		    .previous = error_context_stack, .callback = jphase_ctx, .arg = &phase};
		error_context_stack = &cb;
		PG_TRY();
		{
			WaitForOlderSnapshots(xmin, false);
		}
		PG_FINALLY();
		{
			error_context_stack = cb.previous;
		}
		PG_END_TRY();
		for (int i = 0; i < count; i++)
		{
			sift_index_set_state(journals[i], INDEX_CREATE_SET_VALID);
			CommandCounterIncrement();
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_implied(Relation index, List *pred, bool *implied, SiftErrBuf *eb)
{
	SiftStatus status = SIFT_STATUS_OK;

	SIFT_HOST_TRY(eb, status)
	{
		List *jp = RelationGetIndexPredicate(index);
		*implied = jp == NIL || predicate_implied_by(jp, pred, false);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_sc_tagatt(Relation index, AttrNumber *att, SiftErrBuf *eb)
{
	CF_TRY(eb, *att = sift_conn_journal_tagatt(index));
}
#ifdef SIFT_TESTING

SiftStatus
sift_sc_wait_lock(SiftErrBuf *eb)
{
	CF_TRY(eb, sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL_LOCK));
}
#endif
