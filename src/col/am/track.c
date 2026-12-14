/*
 * col/am/track.c - sift.col_track_old_rows(), the trigger of the option track_changes, and the triggers following the option after ALTER INDEX, by the format of the index
 */
#include "postgres.h"
#include "col/am/track.h"

#include "access/htup_details.h"
#include "access/heapam.h"
#include "storage/bufmgr.h"
#include "access/xact.h"
#include "catalog/pg_index.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "storage/sinval.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "col/am.h"
#include "core/dispatch.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"

PG_FUNCTION_INFO_V1(sift_col_track_old_rows);

static HTAB *served;
static MemoryContext served_cx;
static uint64 served_generation = 1;
static uint64 served_messages;

static void
served_inval(Datum arg, int cacheid, uint32 hashvalue)
{
	served_generation++;
}

static void
served_subxact(SubXactEvent event, SubTransactionId sub, SubTransactionId parent, void *arg)
{
	if (event == SUBXACT_EVENT_ABORT_SUB)
		served_generation++;
}

static void
served_end(XactEvent event, void *arg)
{
	HASH_SEQ_STATUS scan;
	SiftColTrackEntry *entry;

	if (served == NULL || (event != XACT_EVENT_COMMIT && event != XACT_EVENT_ABORT && event != XACT_EVENT_PREPARE &&
						   event != XACT_EVENT_PARALLEL_COMMIT && event != XACT_EVENT_PARALLEL_ABORT))
		return;
	hash_seq_init(&scan, served);
	while ((entry = hash_seq_search(&scan)) != NULL)
		if (entry->release != NULL)
			entry->release(entry->state);
	MemoryContextDelete(served_cx);
	served = NULL;
}

/*
 * The table of the format of the index the trigger serves (format major 1 for none, or one out of service by DROP INDEX CONCURRENTLY); NULL for an index out of service, whose block 0 may
 * not say its format (track_out_of_service)
 */
static const SiftColFormatOps *
served_ops(Oid indexoid)
{
	Relation	index = OidIsValid(indexoid) && sift_col_track_index_live(indexoid) ? try_index_open(indexoid, AccessShareLock) : NULL;
	const SiftColFormatOps *ops = sift_col_ops_of_major(SIFT_FORMAT_MAJOR);

	if (index == NULL)
		return ops;
	if (index->rd_rel->relam == sift_col_am_oid())
		ops = sift_index_quarantined(index) ? NULL : sift_col_ops(index);
	index_close(index, AccessShareLock);
	return ops;
}

SiftColTrackEntry *
sift_col_track_entry(Oid trigger)
{
	static bool hooked;
	SiftColTrackEntry *entry;
	bool		found;

	if (!hooked)
	{
		sift_syscache_register(RELOID, served_inval, (Datum) 0);
		sift_xact_callback(served_end, NULL);
		sift_subxact_callback(served_subxact, NULL);
		hooked = true;
	}
	sift_xact_touch();
	if (served == NULL)
	{
		served_cx = AllocSetContextCreate(TopTransactionContext, "sift_col track cache", ALLOCSET_SMALL_SIZES);
		HASHCTL hc = {.keysize = sizeof(Oid),.entrysize = sizeof(SiftColTrackEntry),.hcxt = served_cx};

		served = hash_create("sift_col track triggers", 8, &hc, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	if (served_messages != SharedInvalidMessageCounter)
	{
		served_messages = SharedInvalidMessageCounter;
		served_generation++;
	}
	entry = hash_search(served, &trigger, HASH_ENTER, &found);
	if (!found)
		*entry = (SiftColTrackEntry) {.trigger = trigger};
	if (entry->generation != served_generation)
	{
		uint64		generation = served_generation;
		Oid			index = sift_col_track_trigger_index(trigger);

		entry->index = index;
		entry->ops = served_ops(index);
		entry->generation = generation;
#ifdef SIFT_TESTING
		entry->muted = false;
#endif
		if (entry->cx == NULL)
			entry->cx = AllocSetContextCreate(served_cx, "sift_col track trigger", ALLOCSET_SMALL_SIZES);
	}
	return entry;
}

/*
 * The trigger of an index out of service, whose format is not read: a row trigger is that of format major 2, which skips the index under the lock its writes hold until the transaction
 * ends and still tells the versions it ends to the ready copies of a REINDEX CONCURRENTLY that rely on it; a statement trigger (only format major 1 makes one) is that of format major 1,
 * which skips the index as well
 */
static const SiftColFormatOps *
track_out_of_service(const TriggerData *td)
{
	return sift_col_ops_of_major(TRIGGER_FIRED_FOR_ROW(td->tg_event) ? SIFT_FORMAT2_MAJOR : SIFT_FORMAT_MAJOR);
}

/*
 * The format of the trigger is the format of the index it serves, not the shape it was made in: an index that REINDEX CONCURRENTLY moved from format major 1 to 2 keeps the triggers
 * of format major 1, whose rows the format 2 reads as it does its own. Its statement triggers have no rows to read: a delete they would have staged is the heap's to tell.
 */
Datum
sift_col_track_old_rows(PG_FUNCTION_ARGS)
{
	TriggerData *td = (TriggerData *) fcinfo->context;
	const SiftColFormatOps *ops = CALLED_AS_TRIGGER(fcinfo) ? sift_col_track_entry(td->tg_trigger->tgoid)->ops : &sift_col_f1_ops;

	return (ops != NULL ? ops : track_out_of_service(td))->track_trigger(fcinfo);
}

void
sift_col_track_reconcile(Relation index)
{
	sift_col_ops(index)->track_reconcile(index);
}

/*
 * An index in service: DROP INDEX CONCURRENTLY marks it dead (indislive) before it waits for the transactions that could still use it, then deletes it holding its lock until it
 * commits. A writer that gets past that mark skips it (it is not read, and a lock on it would wait for the drop, which waits for the writer's lock on the table). An index that is
 * deleted (InvalidOid: the trigger's index is gone) is not in service either.
 */
bool
sift_col_track_index_live(Oid indexoid)
{
	HeapTuple	tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
	bool		live = HeapTupleIsValid(tup) && ((Form_pg_index) GETSTRUCT(tup))->indislive;

	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	return live;
}

OffsetNumber
sift_chain_root(SiftChainRoots *memo, Relation heap, ItemPointer tid)
{
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	CommandId	cid = GetCurrentCommandId(false);
	OffsetNumber root;

	if (!memo->roots_read || memo->rel != RelationGetRelid(heap) || memo->relnumber != heap->rd_locator.relNumber || memo->blk != blk || memo->cid != cid)
	{
		Buffer		buf = ReadBuffer(heap, blk);

		LockBuffer(buf, BUFFER_LOCK_SHARE);
		heap_get_root_tuples(BufferGetPage(buf), memo->roots);
		UnlockReleaseBuffer(buf);
		memo->rel = RelationGetRelid(heap);
		memo->relnumber = heap->rd_locator.relNumber;
		memo->blk = blk;
		memo->cid = cid;
		memo->roots_read = true;
	}
	root = memo->roots[ItemPointerGetOffsetNumber(tid) - 1];
	return OffsetNumberIsValid(root) ? root : ItemPointerGetOffsetNumber(tid);
}
