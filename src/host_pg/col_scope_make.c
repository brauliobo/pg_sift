/*
 * src/host_pg/col_scope_make.c - Thin PG parallel worker, HeapScan/IndexInsert leaf primitives,
 * and op-dispatcher for scope journal creation/validation/ranking (logic in r3_col_ffi/scope_make.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "catalog/dependency.h"
#include "catalog/indexing.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_description.h"
#include "catalog/pg_index.h"
#include "catalog/pg_operator_d.h"
#include "col/scope/journal_fill.h"
#include "commands/comment.h"
#include "commands/progress.h"
#include "common/int.h"
#include "core/cache_slot.h"
#include "core/catmemo.h"
#include "core/damage.h"
#include "core/depend.h"
#include "core/parbuild.h"
#include "core/test_phase.h"
#include "lib/ilist.h"
#include "nodes/bitmapset.h"
#include "parser/parse_node.h"
#include "parser/parse_utilcmd.h"
#include "pgstat.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/acl.h"
#include "utils/backend_status.h"
#include "utils/guc.h"
#include "utils/tuplesort.h"
#define JOURNAL_QUEUE_BYTES (64 * 1024)
#define JOURNAL_LABEL "sift_journal"
#define JOURNAL_COMMENT "Journal of the pairs of \"%s\" (%s, %s), made by CREATE INDEX of a scope index and managed by sift: it records the pairs that change, and goes with the last scope index that uses it."
bool sift_col_journal_empty = false;
bool sift_col_journal_validating = false;
static SiftCatMemo sm_managed_ring;
static bool pending_hooked = false;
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
	int workers;
	int nattrs;
	AttrNumber attrs[FLEXIBLE_ARRAY_MEMBER];
} JournalScan;
typedef struct JournalFill {
	Relation heap;
	JournalIndex *indexes;
	int nindexes;
	BlockNumber page;
} JournalFill;
typedef bool (*JournalRow)(TupleTableSlot *slot, void *arg);
PGDLLEXPORT void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc);
static bool collect_tid(ItemPointer tid, void *arg) {
	tuplesort_putdatum(arg, Int64GetDatum(itemptr_encode(tid)), false);
	return false;
}
static void read_index(Relation heap, JournalIndex *j, int work_kb) {
	IndexVacuumInfo ivinfo = {.index = j->rel, .heaprel = heap, .report_progress = true, .estimated_count = true, .message_level = DEBUG2, .num_heap_tuples = heap->rd_rel->reltuples};
	j->info = BuildIndexInfo(j->rel);
	j->info->ii_Concurrent = true;
	j->tids = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, work_kb, NULL, TUPLESORT_NONE);
	pfree(index_bulk_delete(&ivinfo, NULL, collect_tid, j->tids));
	tuplesort_performsort(j->tids);
}
static void read_index_page(JournalIndex *j, BlockNumber page) {
	memset(j->present, 0, sizeof(j->present));
	while (j->next != PG_INT64_MAX) {
		ItemPointerData tid;
		Datum value;
		bool isnull;
		if (j->next != 0) {
			itemptr_decode(&tid, j->next);
			if (ItemPointerGetBlockNumber(&tid) > page)
				break;
			if (ItemPointerGetBlockNumber(&tid) == page)
				j->present[ItemPointerGetOffsetNumber(&tid) - 1] = true;
		}
		j->next = tuplesort_getdatum(j->tids, true, false, &value, &isnull, NULL) ? DatumGetInt64(value) : PG_INT64_MAX;
	}
}
static bool fill_row(TupleTableSlot *slot, void *arg) {
	JournalFill *fill = arg;
	ItemPointerData tid;
	bool isnull;
	CHECK_FOR_INTERRUPTS();
	itemptr_decode(&tid, DatumGetInt64(slot_getattr(slot, 1, &isnull)));
	BlockNumber page = ItemPointerGetBlockNumber(&tid);
	OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
	for (int i = 0; i < fill->nindexes; i++) {
		JournalIndex *j = &fill->indexes[i];
		Datum values[2];
		bool nulls[2];
		if (fill->page != page)
			read_index_page(j, page);
		if (j->present[off - 1])
			continue;
		for (int k = 0; k < 2; k++)
			values[k] = slot_getattr(slot, j->lanes[k], &nulls[k]);
		index_insert(j->rel, values, nulls, &tid, fill->heap, UNIQUE_CHECK_NO, false, j->info);
		j->present[off - 1] = true;
	}
	if (fill->page != page)
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, page);
	fill->page = page;
	return true;
}
static TupleDesc row_desc(Relation heap, const JournalScan *plan) {
	TupleDesc desc = CreateTemplateTupleDesc(plan->nattrs + 1);
	TupleDescInitEntry(desc, 1, NULL, INT8OID, -1, 0);
	for (int i = 0; i < plan->nattrs; i++) {
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1);
		TupleDescInitEntry(desc, i + 2, NULL, att->atttypid, att->atttypmod, att->attndims);
	}
	sift_tupdesc_finalize(desc);
	return desc;
}
static uint64 scan_journal_rows(Relation heap, Snapshot snap, const JournalScan *plan, BlockNumber first, BlockNumber end, JournalRow consume, void *arg) {
	TableScanDesc scan = table_beginscan_strat(heap, snap, 0, NULL, true, false);
	TupleTableSlot *in = table_slot_create(heap, NULL);
	TupleDesc desc = row_desc(heap, plan);
	TupleTableSlot *out = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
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
				Buffer buf = ((HeapScanDesc)scan)->rs_cbuf;
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				heap_get_root_tuples(BufferGetPage(buf), roots);
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				root_page = page;
			}
			if (!OffsetNumberIsValid(roots[off - 1]))
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", page, off, RelationGetRelationName(heap)));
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
static void *queue_at(void *parts, int worker) { return (char *)parts + (Size)worker * JOURNAL_QUEUE_BYTES; }
static BlockNumber range_start(const JournalScan *plan, int worker) { return sift_rs_f2b_journal_range_start(plan->blocks, plan->workers, worker); }
static bool send_row(TupleTableSlot *slot, void *arg) {
	MinimalTuple tuple = ExecCopySlotMinimalTuple(slot);
	shm_mq_result status = shm_mq_send(arg, tuple->t_len, tuple, false, false);
	pfree(tuple);
	return status == SHM_MQ_SUCCESS;
}
void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc) {
	SiftParWorker w;
	int worker = ParallelWorkerNumber;
	sift_par_worker_begin(&w, toc);
	JournalScan *plan = w.shared;
	shm_mq *queue = queue_at(w.parts, worker);
	shm_mq_set_sender(queue, MyProc);
	shm_mq_handle *handle = shm_mq_attach(queue, seg, NULL);
	(void)scan_journal_rows(w.heap, w.snapshot, plan, range_start(plan, worker), range_start(plan, worker + 1), send_row, handle);
	shm_mq_detach(handle);
	sift_par_worker_end(&w);
}
static int fill_parallel(JournalFill *fill, JournalScan *plan, Snapshot snap, int work_kb, uint64 *examined) {
	int workers = plan->workers, launched = 0;
	SiftParLeader *leader = sift_par_enter(false);
	Size plansize = offsetof(JournalScan, attrs) + (Size)plan->nattrs * sizeof(AttrNumber);
	Tuplestorestate *rows = tuplestore_begin_heap(false, false, work_kb);
	TupleDesc desc = row_desc(fill->heap, plan);
	TupleTableSlot *slot = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	if (sift_par_setup(leader, "sift_scope_journal_worker", workers, plansize, mul_size(workers, JOURNAL_QUEUE_BYTES), snap)) {
		memcpy(leader->shared, plan, plansize);
		for (int w = 0; w < workers; w++)
			shm_mq_set_receiver(shm_mq_create(queue_at(leader->parts, w), JOURNAL_QUEUE_BYTES), MyProc);
		if (sift_par_launch(leader, "scope journal validation", fill->indexes[0].rel, workers, NULL)) {
			PG_TRY();
			{
				launched = leader->pcxt->nworkers_launched;
				for (int w = 0; w < launched; w++) {
					shm_mq_handle *h = shm_mq_attach(queue_at(leader->parts, w), leader->pcxt->seg, leader->pcxt->worker[w].bgwhandle);
					Size bytes;
					void *data;
					while (shm_mq_receive(h, &bytes, &data, false) == SHM_MQ_SUCCESS) {
						MinimalTuple t = palloc(bytes);
						memcpy(t, data, bytes);
						ExecStoreMinimalTuple(t, slot, true);
						tuplestore_puttupleslot(rows, slot);
						(*examined)++;
					}
					ExecClearTuple(slot);
					shm_mq_detach(h);
				}
				sift_par_wait(leader);
			}
			PG_FINALLY();
			{
				sift_par_end(leader);
			}
			PG_END_TRY();
		}
	}
	while (tuplestore_gettupleslot(rows, true, false, slot))
		(void)fill_row(slot, fill);
	ExecDropSingleTupleTableSlot(slot);
	FreeTupleDesc(desc);
	tuplestore_end(rows);
	return launched;
}
void sift_scope_journal_fill(Oid heapid, const List *journals, Snapshot snap) {
	Relation heap = table_open(heapid, NoLock);
	Oid uid;
	int sec, nest;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope journal validation");
	MemoryContext parent = MemoryContextSwitchTo(cx);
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
		int16(*indkeys)[2] = palloc(sizeof(*indkeys) * Max(n, 1));
		int16(*lanes)[2] = palloc(sizeof(*lanes) * Max(n, 1));
		int16 *attrs = palloc_array(int16, Max((Size)n * 2, (Size)1));
		BlockNumber blocks = RelationGetNumberOfBlocks(heap), first = 0;
		uint64 rows = 0;
		foreach_oid(oid, journals) {
			int idx = foreach_current_index(oid);
			indexes[idx].rel = index_open(oid, RowExclusiveLock);
			indkeys[idx][0] = indexes[idx].rel->rd_index->indkey.values[0];
			indkeys[idx][1] = indexes[idx].rel->rd_index->indkey.values[1];
		}
		sift_rs_f2b_plan_journal_fill(indkeys, (uint32)n, blocks, !RelationUsesLocalBuffers(heap) && !IsInParallelMode() && !IsSubTransaction(), max_parallel_workers, max_parallel_maintenance_workers, sift_mem_maint_kb(), attrs, &nattrs,
									  lanes, &workers, &work_kb);
		for (int i = 0; i < n; i++) {
			indexes[i].lanes[0] = lanes[i][0];
			indexes[i].lanes[1] = lanes[i][1];
			pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN);
			read_index(heap, &indexes[i], work_kb);
		}
		JournalScan *plan = palloc0(offsetof(JournalScan, attrs) + mul_size(nattrs, sizeof(AttrNumber)));
		plan->nattrs = nattrs;
		memcpy(plan->attrs, attrs, (Size)nattrs * sizeof(AttrNumber));
		plan->common = (SiftParCommon){RelationGetRelid(heap), linitial_oid(journals), true};
		plan->blocks = blocks;
		plan->workers = workers;
		pfree(indkeys);
		pfree(lanes);
		pfree(attrs);
		JournalFill fill = {heap, indexes, n, InvalidBlockNumber};
		pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, blocks);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
		if (workers > 0) {
			launched = fill_parallel(&fill, plan, snap, work_kb, &rows);
			first = range_start(plan, launched);
		}
		if (first < blocks)
			rows += scan_journal_rows(heap, snap, plan, first, blocks, fill_row, &fill);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, blocks);
		elog(DEBUG1, "sift scope journal validation: pairs_heap_scans=%d workers_launched=%d rows_examined=" UINT64_FORMAT " journals=%d", blocks != 0, launched, rows, n);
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
static void journal_gone(void *arg) { sift_rs_f2b_pending_journal_forget(((PendingJournal *)arg)->index); }
static void journal_subxact(SubXactEvent ev, SubTransactionId sub, SubTransactionId par, void *arg) {
	if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB)
		sift_rs_f2b_pending_journal_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, par);
}
static JournalProgress jprog_save(void) {
	JournalProgress s = {0};
	if (MyBEEntry != NULL) {
		s.command = MyBEEntry->st_progress_command;
		s.target = MyBEEntry->st_progress_command_target;
		memcpy(s.params, MyBEEntry->st_progress_param, sizeof(s.params));
	}
	return s;
}
static void jprog_restore(const JournalProgress *s) {
	int p[PGSTAT_NUM_PROGRESS_PARAM];
	if (s->command == PROGRESS_COMMAND_INVALID)
		return;
	for (int i = 0; i < PGSTAT_NUM_PROGRESS_PARAM; i++)
		p[i] = i;
	pgstat_progress_start_command(s->command, s->target);
	pgstat_progress_update_multi_param(PGSTAT_NUM_PROGRESS_PARAM, p, s->params);
}
static void jphase_ctx(void *arg) {
	const JournalPhase *p = arg;
	if (OidIsValid(p->journal)) {
		char *name = sift_errctx_name(p->journal);
		errcontext("scope journal \"%s\": %s", name, p->what);
		pfree(name);
	} else
		errcontext("scope journals: %s", p->what);
}
static const char *jstmt(Relation rel, const char *m, const char *k, bool conc) {
	return psprintf("CREATE INDEX %sON %s USING sift_col (%s, %s) WITH (track_changes = 'ctid')", conc ? "CONCURRENTLY " : "", quote_qualified_identifier(get_namespace_name(RelationGetNamespace(rel)), RelationGetRelationName(rel)),
					quote_identifier(m), quote_identifier(k));
}
static IndexElem *jcol(const char *name) {
	IndexElem *e = makeNode(IndexElem);
	e->name = pstrdup(name);
	e->ordering = SORTBY_DEFAULT;
	e->nulls_ordering = SORTBY_NULLS_DEFAULT;
	return e;
}
SiftStatus sift_cpg_sm_op(int32 op, CpgCall *c, SiftErrBuf *eb) {
	CF_TRY(eb,
		switch (op) {
		case 1: {
			Oid idx = (Oid)c->u[0];
			bool maybe = false;
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(idx));
			if (HeapTupleIsValid(tup)) {
				Form_pg_index i = (Form_pg_index)GETSTRUCT(tup);
				maybe = i->indnatts == 2 && i->indnkeyatts == 2 && !i->indisunique && heap_attisnull(tup, Anum_pg_index_indpred, NULL);
				ReleaseSysCache(tup);
			}
			if (maybe) {
				tup = SearchSysCache1(RELOID, ObjectIdGetDatum(idx));
				maybe = HeapTupleIsValid(tup) && !heap_attisnull(tup, Anum_pg_class_reloptions, NULL);
				if (HeapTupleIsValid(tup))
					ReleaseSysCache(tup);
			}
			c->b[0] = maybe;
			break;
		}
		case 2:
			c->u[0] = sift_catmemo_begin(&sm_managed_ring);
			break;
		case 3:
			c->b[0] = sift_catmemo_valid(&sm_managed_ring, c->u[0]);
			break;
		case 4:
			c->p[0] = GetComment((Oid)c->u[0], RelationRelationId, 0);
			break;
		case 5: {
			const SiftScopeSpec *s = c->p[0];
			Relation rel = c->p[1];
			Oid relid = RelationGetRelid(rel);
			const char *m = get_attname(relid, (AttrNumber)c->i[0], false);
			const char *k = get_attname(relid, (AttrNumber)c->i[1], false);
			if (!object_ownercheck(RelationRelationId, relid, GetUserId()))
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE),
								errmsg("scope \"%s\": \"%s\" has no sift_col index that journals its changes, and this role cannot make one: it does not own the table", s->key_name, RelationGetRelationName(rel)),
								errhint("The owner of the table makes it: %s.", jstmt(rel, m, k, false))));
			sift_col_drain_writers(relid, ShareRowExclusiveLock);
			LockRelationOid(relid, ShareRowExclusiveLock);
#ifdef SIFT_TESTING
			sift_test_phase_wait(SIFT_TEST_PHASE_COL_JOURNAL_LOCK);
#endif
			break;
		}
		case 6: {
			const SiftScopeSpec *s = c->p[0];
			Relation rel = c->p[1];
			Oid relid = RelationGetRelid(rel);
			const char *m = get_attname(relid, (AttrNumber)c->i[0], false);
			const char *k = get_attname(relid, (AttrNumber)c->i[1], false);
			bool empty = c->b[0];
			char *name = ChooseRelationName(RelationGetRelationName(rel), psprintf("%s_%s", m, k), JOURNAL_LABEL, RelationGetNamespace(rel), false);
			IndexStmt *stmt = makeNode(IndexStmt);
			stmt->idxname = name;
			stmt->relation = makeRangeVar(get_namespace_name(RelationGetNamespace(rel)), pstrdup(RelationGetRelationName(rel)), -1);
			stmt->accessMethod = "sift_col";
			stmt->indexParams = list_make2(jcol(m), jcol(k));
			stmt->options = list_make2(makeDefElem("track_changes", (Node *)makeString("ctid"), -1), makeDefElem("connect", (Node *)makeString("off"), -1));
			stmt = transformIndexStmt(relid, stmt, jstmt(rel, m, k, false));
			if (empty)
				ereport(NOTICE, (errmsg("scope \"%s\": making the journal index \"%s\" of \"%s\" (%s, %s) in the validation of this statement", s->key_name, name, RelationGetRelationName(rel), m, k),
								 errdetail("The writers of \"%s\" wait only until this transaction ends; the index is filled while they go on and is valid when the statement ends. The index goes with the last scope index that uses it.",
										   RelationGetRelationName(rel)),
								 errhint("To name it, place it or keep it, make it first: %s.", jstmt(rel, m, k, true))));
			else
				ereport(NOTICE, (errmsg("scope \"%s\": making the journal index \"%s\" of \"%s\" (%s, %s)", s->key_name, name, RelationGetRelationName(rel), m, k),
								 errdetail("The writers of \"%s\" wait until the build of this index ends, as for CREATE INDEX on it, for as long as it takes to read the relation. The index goes with the last scope index that uses it.",
										   RelationGetRelationName(rel)),
								 errhint("To build it without blocking the writers, name it, place it or keep it, make it first: %s.", jstmt(rel, m, k, true))));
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
				sift_col_journal_empty = false;
				sift_new_format_journal = false;
			}
			PG_END_TRY();
			jprog_restore(&prog);
			CommandCounterIncrement();
			if (empty) {
				sift_index_set_state(addr.objectId, INDEX_DROP_CLEAR_VALID);
				CommandCounterIncrement();
				sift_xact_touch();
				if (!pending_hooked)
					sift_subxact_callback(journal_subxact, NULL);
				pending_hooked = true;
				MemoryContext cx = PortalContext != NULL ? PortalContext : TopTransactionContext;
				PendingJournal *p = MemoryContextAlloc(cx, sizeof(PendingJournal));
				*p = (PendingJournal){addr.objectId, {journal_gone, p, NULL}};
				sift_rs_f2b_pending_journal_add(addr.objectId, GetCurrentSubTransactionId());
				MemoryContextRegisterResetCallback(cx, &p->gone);
			}
			sift_col_track_made(addr.objectId);
			CreateComments(addr.objectId, RelationRelationId, 0, psprintf(JOURNAL_COMMENT, RelationGetRelationName(rel), m, k));
			c->u[0] = addr.objectId;
			break;
		}
		case 7: {
			Relation drel = table_open(DescriptionRelationId, AccessShareLock);
			ScanKeyData key[2];
			List *made = NIL;
			ScanKeyInit(&key[0], Anum_pg_description_classoid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
			ScanKeyInit(&key[1], Anum_pg_description_objsubid, BTEqualStrategyNumber, F_INT4EQ, Int32GetDatum(0));
			SysScanDesc scan = systable_beginscan(drel, InvalidOid, false, NULL, 2, key);
			HeapTuple tup;
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				Form_pg_description d = (Form_pg_description)GETSTRUCT(tup);
				bool isnull;
				Datum descr = heap_getattr(tup, Anum_pg_description_description, RelationGetDescr(drel), &isnull);
				if (!isnull && sift_rs_f2b_managed_journal_comment(TextDatumGetCString(descr)) && get_rel_relkind(d->objoid) == RELKIND_INDEX)
					made = lappend_oid(made, d->objoid);
			}
			systable_endscan(scan);
			table_close(drel, AccessShareLock);
			int n = list_length(made);
			Oid *arr = n > 0 ? palloc_array(Oid, n) : NULL;
			int k = 0;
			foreach_oid(o, made) arr[k++] = o;
			c->p[0] = arr;
			c->u[0] = (uint64)n;
			break;
		}
		case 8: {
			Oid idx = (Oid)c->u[0], heap = IndexGetRelation(idx, true);
			if (!OidIsValid(heap) || sift_conn_children(idx) != NIL || sift_scope_users(idx) != NIL || !ConditionalLockRelationOid(heap, AccessExclusiveLock))
				break;
			if (IndexGetRelation(idx, true) != heap || sift_conn_children(idx) != NIL || sift_scope_users(idx) != NIL) {
				UnlockRelationOid(heap, AccessExclusiveLock);
				break;
			}
			ObjectAddress obj;
			ObjectAddressSet(obj, RelationRelationId, idx);
			sift_drop_object(&obj);
			break;
		}
		case 9:
			c->u[1] = IndexGetRelation((Oid)c->u[0], false);
			break;
		case 10: {
			Oid heap = (Oid)c->u[0];
			const uint32 *oids = c->p[0];
			uint64 n = c->u[1];
			TransactionId limit = (TransactionId)c->u[2];
			List *group = NIL;
			for (uint64 k = 0; k < n; k++)
				group = lappend_oid(group, oids[k]);
			JournalPhase phase = {"waiting for the writers of the table", linitial_oid(group)};
			ErrorContextCallback cb = {.previous = error_context_stack, .callback = jphase_ctx, .arg = &phase};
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
				PushActiveSnapshot(snap);
				JournalProgress prog = jprog_save();
				sift_scope_journal_fill(heap, group, snap);
				jprog_restore(&prog);
				PopActiveSnapshot();
				if (!TransactionIdIsValid(limit) || TransactionIdFollows(snap->xmin, limit))
					limit = snap->xmin;
				UnregisterSnapshot(snap);
			}
			PG_FINALLY();
			{
				error_context_stack = cb.previous;
			}
			PG_END_TRY();
			list_free(group);
			c->u[2] = limit;
			break;
		}
		case 11: {
			JournalPhase phase = {"waiting for the transactions with older snapshots", InvalidOid};
			ErrorContextCallback cb = {.previous = error_context_stack, .callback = jphase_ctx, .arg = &phase};
			error_context_stack = &cb;
			PG_TRY();
			{
				WaitForOlderSnapshots((TransactionId)c->u[0], false);
			}
			PG_FINALLY();
			{
				error_context_stack = cb.previous;
			}
			PG_END_TRY();
			const uint32 *sorted = c->p[0];
			for (uint64 i = 0; i < c->u[1]; i++) {
				sift_index_set_state(sorted[i], INDEX_CREATE_SET_VALID);
				CommandCounterIncrement();
			}
			break;
		}
		case 12: {
			List *l = RelationGetIndexList((Relation)c->p[0]);
			int n = list_length(l);
			Oid *arr = n > 0 ? palloc_array(Oid, n) : NULL;
			int k = 0;
			foreach_oid(o, l) arr[k++] = o;
			c->p[1] = arr;
			c->u[0] = (uint64)n;
			break;
		}
		case 13: {
			Relation idx = index_open((Oid)c->u[0], AccessShareLock);
			bool ok = sift_col_is_index(idx) && sift_index_ready(idx) && (idx->rd_index->indisvalid || c->b[0]) && strcmp(sift_col_options_row_key(idx), "ctid") == 0 && idx->rd_index->indkey.values[0] == (AttrNumber)c->i[0] &&
					  sift_conn_index_column(idx, (AttrNumber)c->i[1]) != InvalidAttrNumber;
			if (ok && !IsBinaryUpgrade) {
				SiftMetaPeek peek = sift_index_quarantined(idx) ? (SiftMetaPeek){0} : sift_meta_peek_format(idx);
				ok = !sift_index_quarantined(idx) && peek.status == SIFT_FMT_KNOWN && peek.major == SIFT_FORMAT_MAJOR && !(peek.flags & SIFT_META_QUARANTINED);
			}
			List *jpred = ok ? RelationGetIndexPredicate(idx) : NIL;
			if (ok && jpred != NIL) {
				if (!c->b[1]) {
					c->p[0] = sift_scope_index_predicate((Oid)c->u[1]);
					c->b[1] = true;
				}
				ok = predicate_implied_by(jpred, (List *)c->p[0], false);
			}
			if (!ok)
				index_close(idx, AccessShareLock);
			c->p[1] = ok ? idx : NULL;
			c->b[2] = ok;
			break;
		}
		case 14: {
			Relation idx = c->p[0] != NULL ? (Relation)c->p[0] : index_open((Oid)c->u[0], AccessShareLock);
			c->i[0] = sift_conn_journal_tagatt(idx);
			if (c->p[0] == NULL)
				index_close(idx, AccessShareLock);
			break;
		}
		case 15:
			index_close((Relation)c->p[0], AccessShareLock);
			break;
		case 16:
			c->b[0] = IsBinaryUpgrade;
			break;
		case 17: {
			Relation idx = c->p[0];
			if (sift_col_track_ctid(idx))
				break;
			foreach_oid(user, sift_scope_users(RelationGetRelid(idx)))
				ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" is the journal of a scope of index \"%s\"", RelationGetRelationName(idx), get_rel_name(user)),
								errhint("The journal keeps track_changes = 'ctid': a read of the scope index learns from it which pairs changed. DROP INDEX %s first to give the scope up.", quote_identifier(sift_rel_name(user)))));
			break;
		}
		default:
			break;
		}
	);
}
bool sift_scope_journal_pending(Oid index) { return sift_rs_f2b_pending_journal_has(index); }
bool sift_scope_journal_managed(Oid index) { CF_RET(NULL, bool, false, sift_rs_scope_journal_managed(index, &_cf_o, &_sift_eb)); }
void sift_scope_journal_drop_unused(void) { CF_CALL(NULL, sift_rs_scope_journal_drop_unused(&_sift_eb)); }
void sift_scope_journals_validate(void) { CF_CALL(NULL, sift_rs_scope_journals_validate(&_sift_eb)); }
List *sift_scope_index_predicate(Oid indexoid) {
	Relation idx = index_open(indexoid, AccessShareLock);
	List *pred = list_copy(RelationGetIndexPredicate(idx));
	index_close(idx, AccessShareLock);
	return pred;
}
Oid sift_scope_journal_index(Relation rel, AttrNumber member, AttrNumber scope_key, Oid pair_btree) { CF_RET(rel, Oid, InvalidOid, sift_rs_scope_journal_index(rel, member, scope_key, pair_btree, &_cf_o, &_sift_eb)); }
Oid sift_scope_hop_journal(Relation rel, int hop, AttrNumber a, AttrNumber b, Oid btree) { CF_RET(rel, Oid, InvalidOid, sift_rs_scope_hop_journal(rel, hop, a, b, btree, &_cf_o, &_sift_eb)); }
void sift_scope_notice_relation(const char *key_name, const char *name, Relation rel) {
	if (rel->rd_rel->relrowsecurity)
		ereport(NOTICE, (errmsg("scope \"%s\": \"%s\" has row-level security enabled", key_name, name), errdetail("A statement of a role the policies apply to reads its join to the relation as written.")));
}
List *sift_scope_users(Oid index) {
	SiftDependScan scan;
	SiftDependEdge e;
	List *users = NIL;
	sift_depend_scan_begin(&scan, RelationRelationId, index, true);
	while (sift_depend_scan_next(&scan, &e)) {
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX) {
			Relation user = index_open(e.rel, AccessShareLock);
			if ((sift_col_is_index(user) || (user->rd_rel->relam == sift_catalog()->scope_am && user->rd_index->indrelid != IndexGetRelation(index, true))) && sift_scope_specs(user) != NULL)
				users = lappend_oid(users, e.rel);
			index_close(user, AccessShareLock);
		}
	}
	sift_depend_scan_end(&scan);
	return users;
}
void sift_scope_journal_alter(Relation index) { CF_CALL(index, sift_rs_scope_journal_alter(index, &_sift_eb)); }
