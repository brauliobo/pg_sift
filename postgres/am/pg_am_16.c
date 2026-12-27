#include "postgres.h"
#include "pgstat.h"
#include "utils/backend_status.h"
#include "table/f1/ffi.h"
#include "catalog/pg_description.h"
#include "catalog/pg_operator_d.h"
#include "col/ffi.h"
#include "col/pg.h"
#include "commands/comment.h"
#include "commands/defrem.h"
#include "commands/progress.h"
#include "commands/tablecmds.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "parser/parse_utilcmd.h"
#include "storage/proc.h"
#include "utils/lsyscache.h"
#include "utils/tuplesort.h"
#include "postgres/ffi.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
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
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/f1/ffi.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/f1/lane.h"
#include "core/ffi.h"
#include "core/maint/ffi.h"

#define JOURNAL_QUEUE_BYTES (64 * 1024)
#define JOURNAL_LABEL "sift_journal"
#define JOURNAL_COMMENT                                                                            \
	"Journal of the pairs of \"%s\" (%s, %s), made by CREATE INDEX of a scope index and managed "  \
	"by sift: it records the pairs that change, and goes with the last scope index that uses it."

PGDLLEXPORT void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc);
static bool pending_hooked;
typedef struct JournalIndex {
	Relation rel;
	IndexInfo *info;
	Tuplesortstate *tids;
	AttrNumber lanes[2];
	int64 next;
	bool present[MaxHeapTuplesPerPage];
} JournalIndex;
typedef struct JournalScan {
	SiftParCommon common;
	BlockNumber blocks;
	int workers, nattrs;
	AttrNumber attrs[FLEXIBLE_ARRAY_MEMBER];
} JournalScan;
typedef struct JournalFill {
	Relation heap;
	JournalIndex *indexes;
	int nindexes;
	BlockNumber page;
} JournalFill;
typedef struct PendingJournal {
	Oid index;
	MemoryContextCallback gone;
} PendingJournal;
typedef struct JournalProgress {
	ProgressCommandType command;
	Oid target;
	int64 params[PGSTAT_NUM_PROGRESS_PARAM];
} JournalProgress;
typedef struct JournalPhase {
	const char *what;
	Oid journal;
} JournalPhase;
typedef bool (*JournalRow)(TupleTableSlot *slot, void *arg);

static void journal_gone(void *arg) { sift_rs_f2b_pending_journal_forget(((PendingJournal *) arg)->index); }
static void journal_subxact(SubXactEvent ev, SubTransactionId sub, SubTransactionId par, void *arg) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_pending_journal_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, par);
}
static JournalProgress jprog_save(void) {
	JournalProgress s = {0};
	if (MyBEEntry) {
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
	if (nm) {
		errcontext("scope journal \"%s\": %s", nm, p->what);
		pfree(nm);
	}
	else
		errcontext("scope journals: %s", p->what);
}
static bool collect_tid(ItemPointer tid, void *arg) {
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
	for (int i = 0; i < fill->nindexes; i++) {
		JournalIndex *j = &fill->indexes[i];
		Datum vals[2];
		bool nls[2];
		if (fill->page != page) {
			memset(j->present, 0, sizeof(j->present));
			while (j->next != PG_INT64_MAX) {
				ItemPointerData xt;
				Datum xv;
				if (j->next != 0) {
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
		if (!j->present[off - 1]) {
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
	while (table_scan_getnextslot(scan, ForwardScanDirection, in)) {
		HeapTuple tuple = ExecFetchSlotHeapTuple(in, false, NULL);
		ItemPointerData root = tuple->t_self;
		CHECK_FOR_INTERRUPTS();
		rows++;
		if (HeapTupleIsHeapOnly(tuple)) {
			BlockNumber page = ItemPointerGetBlockNumber(&root);
			OffsetNumber off = ItemPointerGetOffsetNumber(&root);
			if (root_page != page) {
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
static void * queue_at(void *parts, int w) { return (char *) parts + (Size) w * JOURNAL_QUEUE_BYTES; }
static bool send_row(TupleTableSlot *slot, void *arg) {
	MinimalTuple t = ExecCopySlotMinimalTuple(slot);
	shm_mq_result st = shm_mq_send(arg, t->t_len, t, false, false);
	pfree(t);
	return st == SHM_MQ_SUCCESS;
}
void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc) {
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
		for (int i = 0; i < n; i++) {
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
		if (workers > 0) {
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
				if (sift_par_launch(ldr, "scope journal validation", indexes[0].rel, workers, NULL)) {
					PG_TRY();
					{
						launched = ldr->pcxt->nworkers_launched;
						for (int w = 0; w < launched; w++) {
							shm_mq_handle *h =
							    shm_mq_attach(queue_at(ldr->parts, w), ldr->pcxt->seg,
								              ldr->pcxt->worker[w].bgwhandle);
							Size nb;
							void *dt;
							while (shm_mq_receive(h, &nb, &dt, false) == SHM_MQ_SUCCESS) {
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
		for (int i = 0; i < n; i++) {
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
SiftStatus sift_sc_comment(Oid index, char **out, SiftErrBuf *eb) { CF_TRY(eb, *out = GetComment(index, RelationRelationId, 0)); }
SiftStatus sift_sc_owner(Oid relid, bool *owner, SiftErrBuf *eb) { CF_TRY(eb, *owner = object_ownercheck(RelationRelationId, relid, GetUserId())); }
SiftStatus sift_sc_journal_name(Relation rel, const char *member, const char *key, char **name, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		*name = ChooseRelationName(RelationGetRelationName(rel), psprintf("%s_%s", member, key),
		                           JOURNAL_LABEL, RelationGetNamespace(rel), false);
	); }

SiftStatus
sift_sc_create_journal(Relation rel, const char *m, const char *k, const char *sql, char *name,
                       bool empty, Oid *out, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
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
		if (empty) {
			MemoryContext cx = PortalContext ? PortalContext : TopTransactionContext;
			PendingJournal *p = MemoryContextAlloc(cx, sizeof(PendingJournal));
			sift_index_set_state(addr.objectId, INDEX_DROP_CLEAR_VALID);
			CommandCounterIncrement();
			sift_xact_touch();
			if (!pending_hooked) {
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
	); }

SiftStatus
sift_sc_managed_journals(Oid **journals, int *count, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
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
		while (HeapTupleIsValid(tup = systable_getnext(scan))) {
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
	); }

SiftStatus sift_sc_journal_used(Oid index, bool *used, SiftErrBuf *eb) { CF_TRY(eb, *used = sift_conn_children(index) != NIL || sift_scope_users(index) != NIL); }

SiftStatus
sift_sc_validate_group(Oid heap, TransactionId *xmin, const Oid *journals, int count,
                       SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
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
	); }

SiftStatus
sift_sc_validate_finish(TransactionId xmin, const Oid *journals, int count, SiftErrBuf *eb)
{
	SIFT_LEAF_TRY_ERR(eb,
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
		for (int i = 0; i < count; i++) {
			sift_index_set_state(journals[i], INDEX_CREATE_SET_VALID);
			CommandCounterIncrement();
		}
	); }

SiftStatus sift_sc_implied(Relation index, List *pred, bool *implied, SiftErrBuf *eb) { SIFT_LEAF_TRY_ERR(eb,
		List *jp = RelationGetIndexPredicate(index);
		*implied = jp == NIL || predicate_implied_by(jp, pred, false);
	); }

SiftStatus sift_sc_tagatt(Relation index, AttrNumber *att, SiftErrBuf *eb) { CF_TRY(eb, *att = sift_conn_journal_tagatt(index)); }
#ifdef SIFT_TESTING

SiftStatus sift_sc_wait_lock(SiftErrBuf *eb) { CF_TRY(eb, sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL_LOCK)); }
#endif

static bool index_values(IndexInfo *info, EState *estate, ExprContext *context, TupleTableSlot *slot, Datum *values, bool *nulls) {
	MemoryContextReset(context->ecxt_per_tuple_memory);
	if (info->ii_PredicateState && !ExecQual(info->ii_PredicateState, context))
		return false;
	FormIndexDatum(info, slot, estate, values, nulls);
	return true;
}
static void validate_entry(Relation heap, Relation index, IndexInfo *info, EState *estate, ExprContext *context, TupleTableSlot *slot, ValidateIndexState *state, ItemPointer tid) {
	Datum values[INDEX_MAX_KEYS];
	bool nulls[INDEX_MAX_KEYS];
	if (!index_values(info, estate, context, slot, values, nulls))
		return;
	index_insert(index, values, nulls, tid, heap, info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false,
	             info);
	state->tups_inserted++;
}

SiftStatus
sift_table_pg_build_callback(Relation in_relation, IndexInfo *in_info, EState *estate,
                             ExprContext *exprcontext, TupleTableSlot *in_slot,
                             IndexBuildCallback indexbuildcallback, void *in_arg, uint64 in_amount,
                             bool in_bool, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ItemPointerData tid;
		Datum values[INDEX_MAX_KEYS];
		bool nulls[INDEX_MAX_KEYS];
		sift_key_to_tid(in_amount, &tid);
		if (index_values(in_info, estate, exprcontext, in_slot, values, nulls))
			indexbuildcallback(in_relation, &tid, values, nulls, in_bool, in_arg);
	); }

SiftStatus sift_table_pg_end_executor(Snapshot in_snapshot, TupleTableSlot *in_slot, EState *estate, IndexInfo *in_info, bool in_bool, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (in_bool)
			UnregisterSnapshot(in_snapshot);
		ExecDropSingleTupleTableSlot(in_slot);
		FreeExecutorState(estate);
		(in_info)->ii_ExpressionsState = NIL;
		(in_info)->ii_PredicateState = NULL;
	); }

SiftStatus sift_table_pg_prepare_executor(Relation in_relation, IndexInfo *in_info, EState **out_estate, ExprContext **out_context, TupleTableSlot **out_slot, SiftErrBuf *err) { SIFT_LEAF_TRY(
		EState *es = CreateExecutorState();
		ExprContext *ec = GetPerTupleExprContext(es);
		TupleTableSlot *sl = table_slot_create(in_relation, NULL);
		ec->ecxt_scantuple = sl;
		(in_info)->ii_PredicateState = ExecPrepareQual((in_info)->ii_Predicate, es);
		*out_estate = es;
		*out_context = ec;
		*out_slot = sl;
	); }

SiftStatus
sift_table_pg_validate_version(Relation in_relation, Relation in_relation2, IndexInfo *in_info,
                               EState *estate, ExprContext *exprcontext, TupleTableSlot *in_slot,
                               Snapshot in_snapshot, ValidateIndexState *validateindexstate, int64 in_amount,
                               int64 in_amount2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ItemPointerData tid, own;
		itemptr_decode(&tid, in_amount);
		itemptr_decode(&own, in_amount2);
		if (table_tuple_fetch_row_version(in_relation, &own, in_snapshot, in_slot))
			validate_entry(in_relation, in_relation2, in_info, estate, exprcontext, in_slot,
			               validateindexstate, &tid);
	); }

SiftStatus
sift_table_pg_validate_tuple(Relation in_relation, Relation in_relation2, IndexInfo *in_info, EState *estate,
                             ExprContext *exprcontext, TupleTableSlot *in_slot,
                             ValidateIndexState *validateindexstate, uint64 in_amount, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		ItemPointerData tid;
		sift_key_to_tid(in_amount, &tid);
		validate_entry(in_relation, in_relation2, in_info, estate, exprcontext, in_slot, validateindexstate,
		               &tid);
	); }

SiftStatus
sift_table_pg_index_attrs(IndexInfo *in_info, Bitmapset **out_attrs, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		IndexInfo *ii = in_info;
		Bitmapset *attrs = NULL;
		for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
			if (ii->ii_IndexAttrNumbers[i] != 0)
				attrs =
				    bms_add_member(attrs, ii->ii_IndexAttrNumbers[i] - FirstLowInvalidHeapAttributeNumber);
		}
		pull_varattnos((Node *)ii->ii_Expressions, 1, &attrs);
		pull_varattnos((Node *)ii->ii_Predicate, 1, &attrs);
		*out_attrs = attrs;
	); }

SiftStatus
sift_table_pg_vacuum_indexes(Relation in_relation, int *out_count, Relation **out_indexes,
                             IndexBulkDeleteResult ***out_stats, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		int ni = 0;
		Relation *ir = NULL;
		vac_open_indexes(in_relation, RowExclusiveLock, &ni, &ir);
		*out_count = ni;
		*out_indexes = ir;
		*out_stats = palloc0(Max(ni, 1) * sizeof(IndexBulkDeleteResult *));
	); }

SiftStatus
sift_table_pg_bulk_delete(Relation in_relation, Relation *in_relation2,
                          IndexBulkDeleteResult **indexbulkdeleteresult,
                          BufferAccessStrategy bufferaccessstrategy,
                          IndexBulkDeleteCallback indexbulkdeletecallback, void *in_arg, int in_number,
                          SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = in_relation, *ir = in_relation2;
		IndexBulkDeleteResult **is = indexbulkdeleteresult;
		double nt = rel->rd_rel->reltuples;
		for (int i = 0; i < in_number; i++) {
			IndexVacuumInfo iv = {.index = ir[i],
			                      .heaprel = rel,
			                      .estimated_count = true,
			                      .message_level = DEBUG2,
			                      .num_heap_tuples = nt,
			                      .strategy = bufferaccessstrategy};
			is[i] = index_bulk_delete(&iv, is[i], indexbulkdeletecallback, in_arg);
		}
	); }

SiftStatus
sift_table_pg_cleanup_indexes(Relation in_relation, Relation *in_relation2,
                              IndexBulkDeleteResult **indexbulkdeleteresult,
                              BufferAccessStrategy bufferaccessstrategy, double in_count, int in_number,
                              SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Relation rel = in_relation, *ir = in_relation2;
		IndexBulkDeleteResult **is = indexbulkdeleteresult;
		double nt = in_count;
		for (int i = 0; i < in_number; i++) {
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
	); }

SiftStatus sift_table_pg_vacuum_cutoffs(Relation in_relation, VacuumParams *vacuumparams, TransactionId *out_xmin, MultiXactId *out_oldest, bool *out_aggressive, bool *out_truncate, int *out_level, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		VacuumParams *vp = vacuumparams;
		struct VacuumCutoffs c;
		*out_aggressive = vacuum_get_cutoffs(in_relation, vp, &c);
		*out_oldest = c.OldestMxact;
		*out_truncate = vp->truncate == VACOPTVALUE_ENABLED;
		*out_level = (vp->options & VACOPT_VERBOSE) ? INFO : DEBUG2;
		*out_xmin = c.OldestXmin;
	); }

SiftStatus sift_table_pg_vacuum_relation(Relation in_relation, bool in_bool, SiftErrBuf *err) { SIFT_LEAF_TRY(
		struct VacuumParams vp = {.freeze_min_age = -1,
		                          .freeze_table_age = -1,
		                          .multixact_freeze_min_age = -1,
		                          .multixact_freeze_table_age = -1,
		                          .SIFT_VACPARAM_LOG_MIN_DURATION = -1,
		                          .index_cleanup = VACOPTVALUE_ENABLED,
		                          .truncate = in_bool ? VACOPTVALUE_ENABLED : VACOPTVALUE_DISABLED};
		sift_tbl_relation_vacuum(in_relation, &vp, NULL);
	); }

SiftStatus sift_table_pg_reloptions(Oid in_oid, List **out_options, SiftErrBuf *err) { SIFT_LEAF_TRY(
		HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(in_oid));
		*out_options = NULL;
		if (HeapTupleIsValid(tup)) {
			bool nl;
			Datum opts = SysCacheGetAttr(RELOID, tup, Anum_pg_class_reloptions, &nl);
			if (!nl)
				*out_options = untransformRelOptions(opts);
			ReleaseSysCache(tup);
		}
	); }

SiftStatus
sift_table_pg_cluster_sort(Relation in_relation, Relation in_relation2, Tuplesortstate **out_sort,
                           SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		int wm = (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		*out_sort =
		    tuplesort_begin_cluster(RelationGetDescr(in_relation), in_relation2, wm, NULL, TUPLESORT_NONE);
	); }

SiftStatus sift_table_pg_begin_scan(Relation in_relation, Snapshot in_snapshot, bool in_bool, TableScanDesc *out_scan, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_scan = sift_table_beginscan(in_relation, in_bool ? in_snapshot : SnapshotAny, 0, NULL));
}

SiftStatus sift_table_pg_put_tuple(Tuplesortstate *in_sort, HeapTuple in_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_putheaptuple(in_sort, in_tuple)); }

SiftStatus sift_table_pg_finish_scan(TableScanDesc in_scan, Tuplesortstate *in_sort, SiftErrBuf *err) { SIFT_LEAF_TRY(
		table_endscan(in_scan);
		if (in_sort)
			tuplesort_performsort(in_sort);
	); }

SiftStatus sift_table_pg_get_tuple(Tuplesortstate *in_sort, HeapTuple *out_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_tuple = tuplesort_getheaptuple(in_sort, true)); }

SiftStatus sift_table_pg_end_sort(Tuplesortstate *in_sort, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_end(in_sort)); }

SiftStatus sift_table_pg_begin_index_scan(Relation in_relation, Relation in_relation2, IndexScanDesc *out_scan, SiftErrBuf *err) { SIFT_LEAF_TRY(
		IndexScanDesc is = sift_index_beginscan(in_relation, in_relation2, SnapshotAny, 0);
		index_rescan(is, NULL, 0, NULL, 0);
		*out_scan = is;
	); }

SiftStatus sift_table_pg_next_tid(IndexScanDesc indexscandesc, bool *out_ok, uint64 *out_key, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ItemPointer t = index_getnext_tid(indexscandesc, ForwardScanDirection);
		*out_key = t ? sift_key_from_tid(t) : 0;
		*out_ok = t != NULL;
	); }

SiftStatus sift_table_pg_end_index_scan(IndexScanDesc indexscandesc, SiftErrBuf *err) { SIFT_LEAF_TRY(index_endscan(indexscandesc)); }

SiftStatus
sift_table_pg_heap_sort(TupleDesc in_descriptor, AttrNumber *attrnumber, Oid *in_oid, Oid *in_oid2,
                        int in_number, Tuplesortstate **out_sort, TupleTableSlot **out_slot, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		int wm = (int)(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		TupleDesc td = in_descriptor;
		bool nf[SIFT_TBL_KEY_MAX] = {false};
		*out_sort =
		    tuplesort_begin_heap(td, in_number, attrnumber, in_oid, in_oid2, nf, wm, NULL, TUPLESORT_NONE);
		*out_slot = MakeSingleTupleTableSlot(td, &TTSOpsHeapTuple);
	); }

SiftStatus sift_table_pg_put_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, HeapTuple in_tuple, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (in_tuple)
			ExecForceStoreHeapTuple(in_tuple, in_slot, false);
		tuplesort_puttupleslot(in_sort, in_slot);
	); }

SiftStatus sift_table_pg_minimal_slot(TupleDesc in_descriptor, TupleTableSlot **out_slot, SiftErrBuf *err) { SIFT_LEAF_TRY(*out_slot = MakeSingleTupleTableSlot(in_descriptor, &TTSOpsMinimalTuple)); }

SiftStatus sift_table_pg_get_slot(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok, HeapTuple *out_tuple, bool *out_owned, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool ok = tuplesort_gettupleslot(in_sort, true, false, in_slot, NULL), sf = false;
		*out_tuple = ok ? ExecFetchSlotHeapTuple(in_slot, false, &sf) : NULL;
		*out_owned = sf;
		*out_ok = ok;
	); }

SiftStatus sift_table_pg_validation_next(ValidateIndexState *validateindexstate, bool *out_ok, uint64 *out_key, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum d = 0;
		bool nl = false, ok = tuplesort_getdatum((validateindexstate)->tuplesort, true, false, &d, &nl, NULL);
		*out_key = (uint64)DatumGetInt64(d);
		*out_ok = ok;
	); }

SiftStatus
sift_table_pg_root_sort(Relation in_relation, Snapshot in_snapshot, Tuplesortstate **out_sort,
                        TupleTableSlot **out_input, TupleTableSlot **out_output, TableScanDesc *out_scan,
                        SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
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
	); }

SiftStatus sift_table_pg_next_slot(TableScanDesc in_scan, TupleTableSlot *in_slot, bool *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		bool ok = table_scan_getnextslot(in_scan, ForwardScanDirection, in_slot);
		CHECK_FOR_INTERRUPTS();
		*out_value = ok;
	); }

SiftStatus sift_table_pg_next_root(Tuplesortstate *in_sort, TupleTableSlot *in_slot, bool *out_ok, int64 *out_root, int64 *out_own, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleTableSlot *rows = in_slot;
		bool ok = tuplesort_gettupleslot(in_sort, true, false, rows, NULL), nl;
		CHECK_FOR_INTERRUPTS();
		if (ok) {
			*out_root = DatumGetInt64(slot_getattr(rows, 1, &nl));
			*out_own = DatumGetInt64(slot_getattr(rows, 2, &nl));
		}
		*out_ok = ok;
	); }

SiftStatus sift_table_pg_end_bitmap(TableScanDesc in_scan, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_end_bitmap_scan(in_scan)); }

void sift_table_pg_init_parallel(SiftTblParallel *tblparallel, Relation in_relation) {
	SiftTblParallel *par = tblparallel;
	sift_set_phs_rel((ParallelTableScanDesc)tblparallel, in_relation);
	par->base.phs_syncscan = false;
	par->base.phs_snapshot_any = false;
	par->base.phs_snapshot_off = 0;
}

SiftStatus sift_table_pg_sample_block(SampleScanState *samplescanstate, BlockNumber in_block, uint32 in_number, BlockNumber *out_value, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SampleScanState *ss = samplescanstate;
		*out_value = ss->tsmroutine->NextSampleBlock ? ss->tsmroutine->NextSampleBlock(ss, in_block)
		                                             : (in_number == InvalidBlockNumber ? 0 : in_number + 1);
	); }

SiftStatus sift_table_pg_sample_tuple(SampleScanState *samplescanstate, BlockNumber in_block, OffsetNumber offsetnumber, OffsetNumber *out_value, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*out_value = (samplescanstate)->tsmroutine->NextSampleTuple(samplescanstate, in_block, offsetnumber));
}
