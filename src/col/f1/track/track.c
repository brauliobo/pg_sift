/*
 * col/f1/track/track.c - the statement triggers of an index with track_changes (AFTER UPDATE and AFTER DELETE), and the completeness of its tombstone log.
 *
 * A DELETE, and an UPDATE that changes the key, end a row version without writing a new entry, so the index cannot tell. The triggers (statement, with a transition table of
 * the old rows) hand the old keys to sift.col_track_old_rows, which writes a tombstone for each entry of those keys that no version is live for. The log is complete only with both:
 * before the triggers the deletes were not heard, so the transaction that installs them first writes a tombstone for every row version of the table that is dead now (the
 * baseline), under a lock that holds the writers out. The triggers are the channel: the log keeps the xmin of their catalog rows, and one that is dropped, disabled, enabled again
 * or recreated is another row, which ends the completeness until a new baseline. A read never takes the log for complete on its own word.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/heapam.h"
#include "access/relation.h"
#include "access/htup_details.h"
#include "catalog/pg_am_d.h"
#include "access/skey.h"
#include "access/sysattr.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "access/xact.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_index.h"
#include "catalog/pg_inherits.h"
#include "common/hashfn.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "funcapi.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "tcop/cmdtag.h"
#include "tcop/pquery.h"
#include "storage/bufmgr.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplestore.h"

#include "access/xlog.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/sinval.h"
#include "utils/timestamp.h"

#include "agg/stats.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/track_hear.h"
#include "core/catmemo.h"
#include "core/f1/tomb/tomb.h"
#include "core/restrict.h"
#include "core/visibility/visibility.h"
#include "core/sql/sql.h"

PG_FUNCTION_INFO_V1(sift_col_stamps);

#ifdef SIFT_TESTING
bool		sift_test_no_track = false;
bool		sift_test_no_chain_root = false;
int			sift_test_col_track_gate = 0;
int			sift_test_col_track_decided_gate = 0;
#endif

/* By the schema oid, not LookupFuncName: a qualified name asks for USAGE on the schema, which an owner of the table creating the index need not have. */
static Oid
sift_col_track_lookup(const char *name, bool missing_ok)
{
	Oid			nsp = get_namespace_oid("sift", missing_ok);
	Oid			fn = OidIsValid(nsp) ? GetSysCacheOid3(PROCNAMEARGSNSP, Anum_pg_proc_oid, CStringGetDatum(name),
													   PointerGetDatum(buildoidvector(NULL, 0)), ObjectIdGetDatum(nsp)) : InvalidOid;

	SIFT_INVARIANT(OidIsValid(fn) || missing_ok, "sift: function sift.%s() does not exist", name);
	return fn;
}

Oid
sift_col_track_function(bool missing_ok)
{
	return sift_col_track_lookup(HEAR_FUNCTION, missing_ok);
}

/* The triggers installed: present[i] at all, ok[i] once on each table and as the option made it, and their identities in witness */
static void
channel_read(Relation heap, Relation index, bool present[2], bool ok[2], uint32 witness[2])
{
	Hear		h[2];

	sift_col_hear_read(RelationGetRelid(heap), index, sift_col_hear_find(index, sift_col_track_ctid(index)), h);
	for (int i = 0; i < 2; i++)
	{
		present[i] = h[i].n > 0;
		ok[i] = h[i].ok;
		witness[i] = h[i].witness;
	}
}

static bool subscribed(Oid heapoid);
static bool trackable(Relation heap, Relation index);

/*
 * Why a statement trigger cannot hear what happens to the rows of a table, NULL when it can (the apply worker of a subscription fires none, and a subscription of a parent applies its rows to
 * the partitions; pg_upgrade restores the indexes of an older release into an extension that is not updated yet, which has no function for the trigger).
 */
const char *
sift_col_track_deaf(Relation heap)
{
	if (!OidIsValid(sift_col_track_function(true)))
		return "the extension is not updated to the release that has sift.col_track_old_rows(): run ALTER EXTENSION pg_sift UPDATE";
	foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), false))
		if (subscribed(tbl))
			return "the table is the target of a logical replication subscription, or its parent is, and the apply worker fires no statement trigger";
	return NULL;
}

/* pg_upgrade restores an index as a placeholder, whose files the old cluster's replace, before ALTER EXTENSION UPDATE: an extension of a release without the trigger function has no trigger to make */
bool
sift_col_track_awaits_update(void)
{
	return IsBinaryUpgrade && !OidIsValid(sift_col_track_function(true));
}

/* Are both triggers there as the option made them, and the log's own word on its completeness the one the channel gives (complete, with the witnesses of the triggers): of this release or an earlier one */
static bool
channel_vouched(Relation heap, Relation index, SiftTombLog *log)
{
	bool		present[2],
				ok[2];
	uint32		witness[2];

	channel_read(heap, index, present, ok, witness);
	return ok[0] && ok[1] && log != NULL && (log->chan.flags & SIFT_TOMB_COMPLETE) && log->chan.witness[0] == witness[0] && log->chan.witness[1] == witness[1];
}

/* ... and the log was made complete (or re-baselined) by a release that has the fix: an index of an earlier one is installed again by ALTER INDEX, and re-baselined by sift_col_track_rebaseline */
static bool
channel_as_asked(Relation heap, Relation index, SiftTombLog *log)
{
	return channel_vouched(heap, index, log) && log->chan.flags == SIFT_TOMB_CURRENT;
}

/*
 * The baseline: a tombstone for every address of the table an index entry can name (a root of a chain, a redirect, a dead item) that no version is live for. The
 * caller holds the writers out (the lock of CREATE INDEX and REINDEX, ShareRowExclusiveLock for ALTER INDEX), so what is dead now is dead for good. An address no
 * entry names is harmless: VACUUM drops the tombstone when it frees the address.
 */
static void
baseline(Relation index, Relation heap, SiftTombLog *log)
{
	SnapshotData dirty;
	BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
	TransactionId xid = GetCurrentTransactionId();
	CommandId	cid = GetCurrentCommandId(true);
	Buffer		vmbuf = InvalidBuffer;

	SIFT_TEST_GATE(sift_test_cleanup_gate, 11);
	InitDirtySnapshot(dirty);
	for (BlockNumber blk = 0; blk < nblocks; blk++)
	{
		Buffer		buf;
		Page		page;
		OffsetNumber roots[MaxHeapTuplesPerPage];
		bool		gone[MaxHeapTuplesPerPage];
		int			n = 0;

		CHECK_FOR_INTERRUPTS();
		/* a page every transaction sees whole holds no dead version and no dead item: every root is live */
		if (VM_ALL_VISIBLE(heap, blk, &vmbuf))
			continue;
		buf = ReadBuffer(heap, blk);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		for (OffsetNumber off = FirstOffsetNumber, max = PageGetMaxOffsetNumber(page); off <= max; off++)
		{
			ItemId		lp = PageGetItemId(page, off);
			ItemPointerData tid;
			HeapTupleData tuple;
			bool		all_dead;

			if (!ItemIdIsUsed(lp) || (ItemIdIsNormal(lp) && HeapTupleHeaderIsHeapOnly((HeapTupleHeader) PageGetItem(page, lp))))
				continue;
			ItemPointerSet(&tid, blk, off);
			roots[n] = off;
			gone[n++] = ItemIdIsDead(lp) || !heap_hot_search_buffer(&tid, heap, buf, &dirty, &tuple, &all_dead, true);
		}
		UnlockReleaseBuffer(buf);
		for (int i = 0; i < n; i++)
		{
			ItemPointerData tid;

			ItemPointerSet(&tid, blk, roots[i]);
			if (gone[i])
				sift_tomb_append(index, log, sift_key_from_tid(&tid), xid, cid, SIFT_TOMB_DELETE, 0, 0);
		}
	}
	if (BufferIsValid(vmbuf))
		ReleaseBuffer(vmbuf);
}

/*
 * Is the table the target of a logical replication subscription? The apply worker changes rows without firing statement triggers, so the deletes it applies would
 * not be heard, and nothing in the log would say so.
 */
static bool
subscribed(Oid heapoid)
{
	Relation	rel = table_open(SubscriptionRelRelationId, AccessShareLock);
	ScanKeyData key;
	SysScanDesc scan;
	bool		found;

	ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heapoid));
	scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
	found = HeapTupleIsValid(systable_getnext(scan));
	systable_endscan(scan);
	table_close(rel, AccessShareLock);
	return found;
}

/* track_changes names a column on this index: the table must be one a statement trigger hears (the default off, with a NOTICE, is decided before the build, in sift_col_row_key_prepare) */
void
sift_col_track_check(Relation heap, Relation index)
{
	const char *why;

	if (sift_col_track_ctid(index) && heap->rd_rel->relam != HEAP_TABLE_AM_OID)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("track_changes: table \"%s\" is not a heap table", RelationGetRelationName(heap)),
						errdetail("track_changes = 'ctid' tombstones the heap address of a row version."),
						errhint("WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.")));
	if (!sift_col_track_on(index) || (why = sift_col_track_deaf(heap)) == NULL)
		return;
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("track_changes: table \"%s\" cannot be tracked", RelationGetRelationName(heap)),
					errdetail("%s.", why),
					errhint("WITH (track_changes = 'off') builds the index without it: reads of the index check the heap.")));
}

/*
 * The index of the copy of pg_repack (repack.index_<oid>) takes the place of the index of the table by the swap, and the log it ends with is complete for the table: the copy is a
 * full rewrite of the rows visible to a snapshot, and what the writers do meanwhile pg_repack applies to the copy by statements, which its own triggers hear. The triggers that
 * keep it complete from the swap on are those of the table, which pg_repack leaves in place and the swap does not touch: their identities are the log's witnesses, not those of the
 * triggers of the copy, which go with it.
 */
static void
repack_witness(Relation heap, Relation index, uint32 witness[2])
{
	Oid			oheap = sift_col_repack_origin(heap),
				oindex = sift_col_repack_origin(index);
	Relation	orig;
	Hear		h[2];

	if (!OidIsValid(oheap) || !OidIsValid(oindex) || (orig = try_relation_open(oindex, AccessShareLock)) == NULL)
		return;
	if (orig->rd_rel->relkind == RELKIND_INDEX && orig->rd_rel->relam == index->rd_rel->relam && orig->rd_index->indrelid == oheap)
	{
		sift_col_hear_read(oheap, orig, sift_col_hear_find(orig, sift_col_track_ctid(orig)), h);
		if (h[0].ok && h[1].ok)
		{
			witness[0] = h[0].witness;
			witness[1] = h[1].witness;
		}
	}
	relation_close(orig, AccessShareLock);
}

/* The index has the definition of orig, as a concurrent build copies it: table, access method, key and INCLUDE columns, operator families, collations, uniqueness, expressions, predicate */
static bool
copies(Relation heap, Relation index, Relation orig)
{
	Form_pg_index a = index->rd_index,
				b = orig->rd_index;

	return orig->rd_rel->relkind == RELKIND_INDEX && orig->rd_rel->relam == index->rd_rel->relam && b->indrelid == RelationGetRelid(heap) &&
		b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique &&
		memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 &&
		memcmp(orig->rd_opfamily, index->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 &&
		memcmp(orig->rd_indcollation, index->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 &&
		equal(RelationGetIndexExpressions(orig), RelationGetIndexExpressions(index)) && equal(RelationGetIndexPredicate(orig), RelationGetIndexPredicate(index));
}

typedef struct SiftReindexPair
{
	Oid			copy;
	Oid			origin;
} SiftReindexPair;

static List *reindex_pairs;

static void
clear_reindex_pairs(void *arg)
{
	reindex_pairs = NIL;
}

/* index_concurrently_create_copy holds RowExclusiveLock on its source through
 * the catalog phase. All other source indexes are only held in
 * ShareUpdateExclusiveLock until their own copies are created. */
void
sift_col_ric_record(Oid copy, Oid am)
{
	Relation	indexes;
	SysScanDesc scan;
	ScanKeyData key;
	Oid			heap;
	Oid			origin = InvalidOid;
	SiftReindexPair *pair;
	MemoryContext old;
	HeapTuple	tuple;
	Form_pg_index form;

	if (ActivePortal == NULL || ActivePortal->commandTag != CMDTAG_REINDEX)
		return;
	CommandCounterIncrement();
	if (get_rel_relam(copy) != am || get_rel_relkind(copy) != RELKIND_INDEX)
		return;
	tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(copy));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "created index has no pg_index row");
	form = (Form_pg_index) GETSTRUCT(tuple);
	heap = form->indisready ? InvalidOid : form->indrelid;
	ReleaseSysCache(tuple);
	if (!OidIsValid(heap))
		return;
	indexes = table_open(IndexRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_index_indrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heap));
	scan = systable_beginscan(indexes, IndexIndrelidIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tuple = systable_getnext(scan)))
	{
		Oid			oid = ((Form_pg_index) GETSTRUCT(tuple))->indexrelid;
		bool		seen = false;

		if (oid == copy || !CheckRelationOidLockedByMe(oid, RowExclusiveLock, false) || get_rel_relam(oid) != am)
			continue;
		foreach_ptr(SiftReindexPair, p, reindex_pairs)
			seen |= p->origin == oid;
		if (seen)
			continue;
		SIFT_INVARIANT(!OidIsValid(origin), "concurrent reindex copy has multiple sources");
		origin = oid;
	}
	systable_endscan(scan);
	table_close(indexes, AccessShareLock);
	SIFT_INVARIANT(OidIsValid(origin), "concurrent reindex copy has no source");
	old = MemoryContextSwitchTo(ActivePortal->portalContext);
	if (reindex_pairs == NIL)
	{
		MemoryContextCallback *cleanup = palloc(sizeof(*cleanup));

		*cleanup = (MemoryContextCallback) {.func = clear_reindex_pairs};
		MemoryContextRegisterResetCallback(ActivePortal->portalContext, cleanup);
	}
	pair = palloc(sizeof(*pair));
	*pair = (SiftReindexPair) {copy, origin};
	reindex_pairs = lappend(reindex_pairs, pair);
	MemoryContextSwitchTo(old);
}

Oid
sift_col_ric_origin(Relation index)
{
	foreach_ptr(SiftReindexPair, p, reindex_pairs)
		if (p->copy == RelationGetRelid(index))
			return p->origin;
	return InvalidOid;
}

/* The index is out of service, or its block 0 does not say its format: one that no write has found damaged yet is not read either */
static bool
out_of_service(Relation index)
{
	return sift_index_quarantined(index) || sift_meta_peek_format(index).status != SIFT_FMT_KNOWN;
}

/* The two triggers of orig are on every table that must be heard (it is in service: its block 0 says its format) */
static bool
heard_whole(Relation heap, Relation orig)
{
	List	   *trigs;
	Hear		h[2];

	if (out_of_service(orig))
		return false;
	trigs = sift_col_hear_find(orig, sift_col_track_ctid(orig));
	sift_col_hear_read(RelationGetRelid(heap), orig, trigs, h);
	list_free_deep(trigs);
	return h[0].whole && h[1].whole;
}

/* The index is a copy of origin (triggered: and origin has its two triggers) */
static bool
copied_from(Relation heap, Relation index, Oid origin, bool triggered)
{
	Relation	orig;
	bool		ok;

	if (!OidIsValid(origin) || origin == RelationGetRelid(index) || (orig = try_relation_open(origin, AccessShareLock)) == NULL)
		return false;
	ok = copies(heap, index, orig) && (!triggered || heard_whole(heap, orig));
	relation_close(orig, AccessShareLock);
	return ok;
}

/* A concurrent reindex records the source when PostgreSQL creates the copy. */
Oid
sift_col_swap_origin(Relation heap, Relation index, bool triggered)
{
	Oid			origin = sift_col_ric_origin(index);

	if (!OidIsValid(origin))
		origin = sift_col_repack_index_oid(RelationGetRelationName(index));
	return copied_from(heap, index, origin, triggered) ? origin : InvalidOid;
}

/* Origin's triggers can stay with the copy at REINDEX CONCURRENTLY swap only when origin has the same Format 1 per-event trigger shape (not Format 2's combined trigger). */
static bool
can_reuse_origin(Relation heap, Relation index, Oid origin)
{
	Relation	orig;
	List	   *trigs;
	Hear		h[2];
	bool		ok = false;

	if (!OidIsValid(origin) || (orig = try_relation_open(origin, AccessShareLock)) == NULL)
		return false;
	if (!out_of_service(orig) && !sift_col_ops(orig)->tracks_addresses &&
		sift_col_track_ctid(orig) == sift_col_track_ctid(index))
	{
		trigs = sift_col_hear_find(orig, sift_col_track_ctid(index));
		sift_col_hear_read(RelationGetRelid(heap), index, trigs, h);
		ok = h[0].whole && h[1].whole;
		foreach_ptr(HearTrig, t, trigs)
			ok &= t->shape && (t->events == HEAR_EVENT(0) || t->events == HEAR_EVENT(1));
		list_free_deep(trigs);
	}
	relation_close(orig, AccessShareLock);
	return ok;
}

static void request_track_rearm(Relation index);

/*
 * Installs the two triggers and makes the log complete: unless all is in place already (a new baseline whenever a trigger is new or another row). A NOTICE says it. Triggers that are not what
 * the option makes and cannot be made under the lock the caller holds (may_make_triggers) are left, and the log stays incomplete: the reads check the heap.
 */
void
sift_col_track_install(Relation heap, Relation index, bool concurrent)
{
	SiftTombLog *log = sift_col_log(index);
	SiftTombChan chan = {.flags = SIFT_TOMB_CURRENT};
	bool		present[2],
				ok[2];

	if (log == NULL)
	{
		sift_col_log_create(index);
		log = sift_col_log(index);
	}
#ifdef SIFT_TESTING
	sift_test_hold(sift_test_col_track_gate);
#endif
	if (channel_as_asked(heap, index, log))
		return;
	channel_read(heap, index, present, ok, chan.witness);
	/*
	 * The triggers stay when they are what the option made, whatever log they come to: the log names their identities and its baseline is taken under the lock of the caller. The copy of a
	 * concurrent swap has none of its own when origin's triggers already match Format 1's per-event shape: dropping the old index would drop them with it, and DROP TRIGGER takes the lock that
	 * no writer gets past. When origin has another format's trigger shape (Format 2 -> Format 1) or no valid triggers, the copy makes its own and keeps them across the swap.
	 */
	if (!(ok[0] && ok[1]) && (!concurrent || !can_reuse_origin(heap, index, sift_col_swap_origin(heap, index, true))))
	{
		bool		may = sift_col_hear_may_make(heap, index, concurrent);

#ifdef SIFT_TESTING
		sift_test_hold(sift_test_col_track_decided_gate);
#endif
		if (!may)
		{
			ereport(NOTICE, (errmsg("sift_col index \"%s\": its track_changes triggers were not made, so its log is not complete", sift_col_final_name(index)),
							 errdetail("Another statement holds the table, or a table above it, and a REINDEX does not wait for it. The maintenance worker makes missing triggers; ALTER INDEX makes any other."),
							 errhint("ALTER INDEX %s SET (track_changes = 'off'), then SET (track_changes = %s)", sift_col_index_ref(index), quote_literal_cstr(sift_col_options_row_key(index)))));
			request_track_rearm(index);
			return;
		}
		if (concurrent)
			foreach_oid(tbl, sift_col_hear_tables(RelationGetRelid(heap), sift_col_track_ctid(index)))
				sift_col_drain_writers(tbl, ShareRowExclusiveLock);
		sift_col_hear_drop_all(index);
		sift_col_hear_create(heap, index);
		CommandCounterIncrement();
		if (concurrent)
		{
			Oid			ric_origin = sift_col_ric_origin(index);

			if (OidIsValid(ric_origin))
				sift_col_hear_defer_swap(ric_origin, index);
		}
	}
	/* writers run beside a concurrent build: what they ended before the triggers is not known, so the log is not complete */
	if (concurrent)
	{
		ereport(NOTICE, (errmsg("sift_col index \"%s\": track_changes log is not complete after a concurrent build", sift_col_final_name(index)),
						 errhint("The next VACUUM completes the log; REINDEX INDEX %s without CONCURRENTLY does it now.", sift_col_index_ref(index))));
		return;
	}
	baseline(index, heap, log);
	channel_read(heap, index, present, ok, chan.witness);
	SIFT_INVARIANT(ok[0] && ok[1], "the triggers of index %u were not created", RelationGetRelid(index));
	repack_witness(heap, index, chan.witness);
	chan.base_xid = GetCurrentTransactionId();
	sift_tomb_set_chan(index, log, &chan);
}

/*
 * Is the log due for the re-baseline: the triggers do what the option asks and the log is not current for them. That is a log written before the fix (flags COMPLETE alone: 4.0.0 to 4.1.1),
 * one made while the triggers were not there (a concurrent build, a table that was a partition) or not these (pg_upgrade and a restore make the triggers again, as CREATE INDEX does, and the log
 * names the identities of the old ones), and one whose re-baseline began and aborted (the flags are set in place, the transaction is not: the log then names a transaction that never
 * committed). The identities the triggers have now are returned in witness. Triggers that are disabled, or enabled for the origin only, do not do what the option asks: that log waits for
 * ALTER INDEX or REINDEX.
 */
static bool
log_needs_rebaseline(const SiftTombLog *log, const uint32 witness[2])
{
	return log->chan.flags != SIFT_TOMB_CURRENT || witness[0] != log->chan.witness[0] || witness[1] != log->chan.witness[1] ||
		(TransactionIdIsNormal(log->chan.base_xid) && sift_xid_state(log->chan.base_xid) == SIFT_XID_ABORTED);
}

static bool
rebaseline_due(Relation heap, Relation index, const SiftTombLog *log, uint32 witness[2])
{
	bool		present[2],
				ok[2];

	channel_read(heap, index, present, ok, witness);
	if (!ok[0] || !ok[1])
		return false;
	return log_needs_rebaseline(log, witness);
}

static void
request_track_rearm(Relation index)
{
	SiftMaintReq req;
	SiftMaintEnq enq;

	if (!sift_async_maintenance || !IsUnderPostmaster || IsParallelWorker() || RecoveryInProgress() ||
		index->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !sift_col_track_on(index))
		return;
	req = (SiftMaintReq) {
		.db = MyDatabaseId,
		.rel = RelationGetRelid(index),
		.kind = SIFT_MK_TRACK_SEAL,
		.tier = SIFT_MAINT_TIER_DEFAULT,
	};
	enq = sift_maint_enqueue_here(&req);
	if (enq != SIFT_ENQ_UNAVAILABLE)
	{
		if (enq != SIFT_ENQ_COALESCED)
			sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
		return;
	}
	if (sift_maint_register_worker(index, SIFT_WK_COL_TRACK))
		sift_stat_add(SIFT_STAT_MAINT_ASKS, 1);
}

/*
 * Requests the maintenance worker to re-arm missing or wrong-shape triggers (e.g. after a concurrent build that could not take the lock, or a cross-format swap) found during VACUUM, without
 * overriding user-disabled or origin-only triggers (ENABLE TRIGGER ALL stays with the worker or ALTER INDEX).
 */
static void
request_rearm_if_missing(Relation index, Relation heap)
{
	List	   *trigs;
	HearPlan	plan;
	bool		needed;

	if (!sift_index_ready(index) || !index->rd_index->indisvalid)
		return;
	trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
	plan = sift_col_hear_plan(heap, index, trigs);
	needed = !plan.bad && plan.make != NIL && plan.enable == NIL;
	list_free_deep(trigs);
	if (needed)
		request_track_rearm(index);
}

/*
 * The repair of a log that cannot be taken for complete (rebaseline_due): the statements of a library before the fix that moved the command id left row versions without a tombstone (every
 * release since 4.0.0, docs/releases/v4.1.1.md), and statements that ran while the triggers were not there or not these (a concurrent build, a restore, pg_upgrade) may have too. The baseline of
 * the install does what is needed, with the triggers as they are: a tombstone for every address of the table that no version is live for, then the log is complete from this transaction on and
 * names the triggers as they are. The caller holds ShareUpdateExclusiveLock on the table, which keeps a VACUUM out (it frees an address that a new row then takes, and the tombstone of the
 * baseline would hide that row), keeps the triggers as they are (every change to one takes a stronger lock), and lets the writers go on: a version a writer ends meanwhile gets its tombstone
 * from the trigger, and the readers whose snapshot does not see this transaction check the heap (sift_col_track_ok). 71 ms (a vacuumed table) to 119 ms (30,000 rows each updated, deleted and
 * inserted since the VACUUM) for 600,000 rows, 3 kB to 14 MB of WAL. Not on a standby, which has the result by replication, and reads the heap until then.
 * Returns whether it ran: not for a log that is current, an index that does not track, or triggers that are not what the option made (missing or wrong-shape triggers are re-armed when the table
 * lock is free; user-disabled or origin-only triggers wait for the worker or ALTER INDEX).
 */
bool
sift_col_track_rebaseline(Relation index, Relation heap)
{
	SiftTombLog *log;
	SiftTombChan chan;
	bool		present[2],
				ok[2];
	bool		orphans_clean;

	Assert(CheckRelationLockedByMe(heap, ShareUpdateExclusiveLock, true));
	if (RecoveryInProgress() || !sift_index_ready(index) || !index->rd_index->indisvalid ||
		index->rd_index->indrelid != RelationGetRelid(heap) ||
		!trackable(heap, index) || (log = sift_col_log(index)) == NULL)
		return false;
	orphans_clean = sift_col_track_clean_orphans(RelationGetRelid(heap));
	channel_read(heap, index, present, ok, chan.witness);
	if (!ok[0] || !ok[1])
	{
		request_rearm_if_missing(index, heap);
		if (!orphans_clean)
			request_track_rearm(index);
		return false;
	}
	if (!orphans_clean)
		request_track_rearm(index);
	if (!log_needs_rebaseline(log, chan.witness))
		return false;
	baseline(index, heap, log);
	chan.flags = SIFT_TOMB_CURRENT;
	chan.base_xid = GetCurrentTransactionId();
	sift_tomb_set_chan(index, log, &chan);
	return true;
}

/*
 * Triggers that are the option's but for being enabled for the origin only: what ENABLE TRIGGER makes of them after DISABLE TRIGGER ALL (pg_restore --disable-triggers does both). They fire
 * for a session with the usual session_replication_role and not for one with replica (a data loader), which writes unheard, so the log is not taken for complete; a trigger that is disabled is
 * the user's decision and stays so. And no trigger at all for an index that tracks (a REINDEX that found another statement holding the table did not make them: may_make_triggers).
 */
bool
sift_col_track_rearmable(Relation index, Relation heap)
{
	List	   *trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
	HearPlan	plan = sift_col_hear_plan(heap, index, trigs);

	if (trigs == NIL)
		return sift_index_ready(index) && trackable(heap, index);
	return !plan.bad && !sift_col_hear_plan_empty(&plan);
}

/*
 * Enables them for every session again (or makes them), as ALTER INDEX does by making them: the catalog change of ENABLE ALWAYS TRIGGER, which takes the ShareRowExclusiveLock of the table that the caller
 * holds (and keeps the writers out of it until it commits: a catalog row or two). The log is not complete for them yet: the re-baseline follows, under the lock that lets writers in.
 */
bool
sift_col_track_rearm(Relation index, Relation heap)
{
	HearPlan	plan;
	bool		ok;

	Assert(CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true));
	if (RecoveryInProgress() || !trackable(heap, index) || !sift_col_track_rearmable(index, heap))
		return false;
	plan = sift_col_hear_plan(heap, index, sift_col_hear_find(index, sift_col_track_ctid(index)));
	ok = sift_col_hear_apply(heap, index, &plan);
	if (ok)
		sift_col_track_clean_orphans(RelationGetRelid(heap));
	return ok;
}

/*
 * A read that takes the heap for a log that may be due for the re-baseline asks the worker for it, once per naptime for an index in this backend and under the backoff of the index
 * (the table may be one nobody writes or vacuums). The maintenance worker and VACUUM re-baseline it as well, whichever comes first; sift.col_auto_merge = off leaves it to VACUUM.
 */
void
sift_col_track_ask(Relation index, Relation heap)
{
	static Oid	asked = InvalidOid;
	static TimestampTz asked_at = 0;
	SiftTombLog *log;
	TimestampTz now;
	uint32		witness[2];

	if (!sift_async_maintenance || !IsUnderPostmaster || IsParallelWorker() || RecoveryInProgress() ||
		index->rd_rel->relpersistence == RELPERSISTENCE_TEMP || !sift_col_track_on(index))
		return;
	now = GetCurrentTimestamp();
	if (asked == RelationGetRelid(index) && now - asked_at < (int64) sift_maintenance_naptime * 1000)
		return;
	asked = RelationGetRelid(index);
	asked_at = now;
	if ((log = sift_col_log(index)) != NULL && (rebaseline_due(heap, index, log, witness) || sift_col_track_rearmable(index, heap)))
		request_track_rearm(index);
}

/*
 * The tables whose statements the triggers of an index must hear changed: the table became a partition or an inheritance child (ATTACH PARTITION, INHERIT), or left its parent (DETACH PARTITION,
 * NO INHERIT), or the tree it is a partition of did. The triggers of the new parents are made and those of the old ones dropped; the log stays complete when it was (the triggers it names heard
 * every statement until now, and the new ones hear them from the commit of this statement on, which holds the lock of the table), with the identities of the triggers it has now. Triggers that
 * cannot be made now (a table above is busy, a trigger is disabled, a subscription feeds a parent) end the completeness: the maintenance worker makes them and the log is baselined again.
 * Called by the event trigger of ALTER TABLE, which runs in every session whether the library was loaded before or not, and in the transaction that holds the lock of the table.
 */
static void
rechain_index(Relation heap, Relation index)
{
	SiftTombLog *log = sift_col_log(index);
	List	   *trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
	uint32		witness[2];
	bool		vouched = log != NULL && log->chan.flags == SIFT_TOMB_CURRENT && sift_col_hear_all_ok(trigs, 0, &witness[0]) && sift_col_hear_all_ok(trigs, 1, &witness[1]) &&
		witness[0] == log->chan.witness[0] && witness[1] == log->chan.witness[1];
	HearPlan	plan = sift_col_hear_plan(heap, index, trigs);
	bool		heard = sift_col_track_deaf(heap) == NULL && !plan.bad && sift_col_hear_apply(heap, index, &plan);
	SiftTombChan chan = {0};

	if (!vouched)
		return;
	if (heard)
	{
		trigs = sift_col_hear_find(index, sift_col_track_ctid(index));
		chan = log->chan;
		chan.witness[0] = sift_col_hear_witness(trigs, 0);
		chan.witness[1] = sift_col_hear_witness(trigs, 1);
	}
	sift_tomb_set_chan(index, log, &chan);
}

void
sift_col_track_rechain(Oid relid)
{
	if (!OidIsValid(relid))
		return;
	foreach_oid(tbl, find_all_inheritors(relid, NoLock, NULL))
	{
		Relation	heap = try_relation_open(tbl, AccessShareLock);

		if (heap == NULL)
			continue;
		if (heap->rd_rel->relkind == RELKIND_RELATION)
			foreach_oid(ioid, RelationGetIndexList(heap))
			{
				Relation	index = index_open(ioid, RowExclusiveLock);

				if (index->rd_rel->relkind == RELKIND_INDEX && sift_col_is_index(index) && !sift_index_quarantined(index) &&
					sift_col_format_major(index) == SIFT_FORMAT_MAJOR &&
					sift_col_track_on(index))
					rechain_index(heap, index);
				index_close(index, NoLock);
			}
		relation_close(heap, NoLock);
	}
}

/* The option is off: no trigger and no completeness */
static void
sift_col_track_remove(Relation index)
{
	SiftTombLog *log = RelationGetNumberOfBlocks(index) != 0 ? sift_col_log(index) : NULL;

	sift_col_hear_remove(index);
	if (log != NULL && log->chan.flags != 0)
		sift_tomb_set_chan(index, log, &(SiftTombChan) {0});
}

/* After ALTER INDEX: the triggers follow the option */
void
sift_col_f1_track_reconcile(Relation index)
{
	Relation	heap;
	bool		done;

	/* an ALTER INDEX of any other option must not hold the writers of the table out: lock it only to install or to drop */
	if (sift_col_track_on(index))
	{
		if (RelationGetNumberOfBlocks(index) == 0)
			return;
		heap = sift_col_open_heap_briefly(index, AccessShareLock, "read its track_changes triggers");
		done = channel_as_asked(heap, index, sift_col_log(index));
		table_close(heap, AccessShareLock);
		if (done)
			return;
		heap = sift_col_open_heap_briefly(index, ShareRowExclusiveLock, "change its track_changes triggers");
		sift_col_track_check(heap, index);
		sift_col_track_install(heap, index, false);
		table_close(heap, NoLock);
		if (sift_col_track_ctid(index))
			ereport(NOTICE, (errmsg("sift_col index \"%s\": track_changes = ctid queues about 42 bytes a changed row", sift_col_final_name(index)),
							 errhint("Before a huge UPDATE or DELETE: ALTER INDEX %s SET (track_changes = 'off'), then 'ctid' again.", sift_col_index_ref(index))));
		return;
	}
	if (sift_col_hear_find(index, false) == NIL)
		return;
	heap = sift_col_open_heap_briefly(index, AccessExclusiveLock, "change its track_changes triggers");
	sift_col_track_remove(index);
	table_close(heap, NoLock);
}

/*
 * Did this transaction make the log complete (the baseline of CREATE INDEX, REINDEX or ALTER INDEX)? The baseline tombstones carry its xid and the command that ran it, and the
 * transaction sees them as its own deletes from its next command on, whatever snapshot it reads with: a REPEATABLE READ snapshot taken before the baseline still sees the versions
 * that a transaction committed since had ended (the baseline stamps them dead now), and the log would hide them. The reads of that transaction check the heap.
 */
bool
sift_col_track_own(const SiftTombLog *log)
{
	return log->chan.flags == SIFT_TOMB_CURRENT && TransactionIdIsCurrentTransactionId(log->chan.base_xid);
}

/* The log needs tracking triggers that fire and, for row-key tracking, a key that is still unique and NOT NULL. */
static bool
trackable(Relation heap, Relation index)
{
	SiftColRel *r;

	if (!sift_col_track_on(index))
		return false;
	r = sift_col_rel(index);
	if (r->rowkey)
	{
		AttrNumber	hatt = index->rd_index->indkey.values[r->rowkey_attno - 1];

		if (!sift_col_row_key_notnull(heap, hatt) || !OidIsValid(sift_col_row_key_unique(heap, hatt)))
			return false;
	}
	return sift_col_track_deaf(heap) == NULL;
}

/*
 * What the catalogs say of the channel of an index: the table can be tracked, and the triggers installed (their identities in witness). A read asks it for each journal it vouches for,
 * 70,000 instructions of catalog scans (pg_depend, pg_trigger, pg_inherits, pg_subscription_rel), and the answer changes only with DDL: every catalog change, a trigger dropped, disabled,
 * enabled again or recreated included (it invalidates the relcache entry of the table), reaches the other backends as a shared invalidation message, which counts in
 * SharedInvalidMessageCounter when the backend accepts it (at the lock of a relation it opens, at the start of a statement or of a transaction), the messages of its own committed DDL
 * among them. The answer is kept for the counter it was read at, and not at all in a transaction that has an xid: its own DDL is not counted before it commits. No callback of the
 * relcache is taken (check-relcache-slots.sh): the counter is read, and a hit costs a handful of loads.
 */
/* the answers the memos of the catalog state gave without asking the catalogs (col/f1/track/track.c, col/scope/journal.c, col/scope/decl.c, col/f1/scan/scope.c, agg/scope.c): what sift._test_catalog_memos() reports */
uint64		sift_catalog_memo_hits;

#define TRACK_MEMO_N 8
static struct TrackMemo
{
	Oid			heap;
	Oid			index;
	uint64		gen;
	bool		trackable;
	bool		ok[2];
	uint32		witness[2];
} track_memo[TRACK_MEMO_N];
static SiftCatMemo track_memo_ring;

static bool
track_state(Relation heap, Relation index, bool ok[2], uint32 witness[2])
{
	const SiftCatMemoSnap snap = sift_catmemo_begin(&track_memo_ring);
	struct TrackMemo m = {RelationGetRelid(heap), RelationGetRelid(index), snap.gen};
	bool		present[2];

	for (int i = 0; snap.keep && i < TRACK_MEMO_N; i++)
		if (track_memo[i].heap == m.heap && track_memo[i].index == m.index && track_memo[i].gen == snap.gen)
		{
			memcpy(ok, track_memo[i].ok, sizeof(m.ok));
			memcpy(witness, track_memo[i].witness, sizeof(m.witness));
			sift_catalog_memo_hits++;
			return track_memo[i].trackable;
		}
	if ((m.trackable = trackable(heap, index)))
		channel_read(heap, index, present, m.ok, m.witness);
	if (sift_catmemo_valid(&track_memo_ring, snap))
		track_memo[SIFT_CATMEMO_SLOT(track_memo_ring, TRACK_MEMO_N)] = m;
	memcpy(ok, m.ok, sizeof(m.ok));
	memcpy(witness, m.witness, sizeof(m.witness));
	return m.trackable;
}

/*
 * May a read take the log for the whole truth about which entries are live: the log was made complete, the triggers are the ones that did it, and the table still has its unique index on the key. With a snapshot, also that it is an MVCC one that sees the transaction that made the log complete.
 */
bool
sift_col_track_ok(Relation index, Relation heap, Snapshot snap)
{
	return sift_col_track_ok_log(index, heap, snap, sift_col_log_header(index));
}

/* ... for the log of the index the caller has taken (sift_col_log) */
bool
sift_col_track_ok_log(Relation index, Relation heap, Snapshot snap, SiftTombLog *log)
{
	bool		ok[2];
	uint32		witness[2];

	if (!track_state(heap, index, ok, witness))
		return false;
	if (log == NULL || log->chan.flags != SIFT_TOMB_CURRENT)
		return false;
	if (!ok[0] || !ok[1] || witness[0] != log->chan.witness[0] || witness[1] != log->chan.witness[1])
		return false;
	if (snap == NULL)
		return true;
	/* a statement of this transaction that ends versions of the table has not been heard yet (sift_col_ends_rows) */
	if (sift_col_ends_rows(RelationGetRelid(heap)))
		return false;
	if (snap->snapshot_type == SNAPSHOT_MVCC && sift_col_track_own(log) && sift_col_track_made_before(RelationGetRelid(index), snap))
		return true;
	/* not the transaction that made the log (REINDEX, ALTER INDEX): its snapshot may be older than the baseline, which ends versions that snapshot still sees (sift_col_track_own) */
	return snap->snapshot_type == SNAPSHOT_MVCC && !sift_col_track_own(log) &&
		!XidInMVCCSnapshot(log->chan.base_xid, snap) && sift_xid_state(log->chan.base_xid) == SIFT_XID_COMMITTED;
}

/* Whether the index tracks changes and its log is not complete: after a concurrent build only the triggers hear, so no read can rely on the log */
bool
sift_col_track_incomplete(Relation index)
{
	SiftTombLog *log = sift_col_track_on(index) ? sift_col_log_header(index) : NULL;

	return log != NULL && !(log->chan.flags & SIFT_TOMB_COMPLETE);
}

/* sift.col_tracking(index): what the log can be taken for, and which part is missing */
Datum
sift_col_f1_tracking(PG_FUNCTION_ARGS)
{
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	Relation	heap;
	Datum		v[4];
	bool		nulls[4] = {false};
	SiftTombLog *log;

	SIFT_COL_OPEN_GATE();
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	log = sift_col_track_on(index) ? sift_col_log_header(index) : NULL;
	v[0] = BoolGetDatum(sift_col_track_on(index));
	v[1] = BoolGetDatum(log != NULL && channel_vouched(heap, index, log));
	v[2] = BoolGetDatum(log != NULL && (log->chan.flags & SIFT_TOMB_COMPLETE));
	v[3] = BoolGetDatum(sift_col_track_ok(index, heap, NULL));
	table_close(heap, NoLock);
	index_close(index, NoLock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}

/* The segments of an index and the xid before which every inserter of their entries committed (NULL: the segment does not say, and reads check the heap for its rows) */
Datum
sift_col_stamps(PG_FUNCTION_ARGS)
{
	Relation	index = sift_col_open_inspect(PG_GETARG_OID(0), NULL);
	SiftDirSnapshot *snap;

	InitMaterializedSRF(fcinfo, 0);
	snap = sift_dir_read(index);
	for (int i = 0; i < snap->nsegs; i++)
	{
		const SiftSegEntry *e = &snap->segs[i];
		Datum		v[3];
		bool		nulls[3] = {false};
		TransactionId x = InvalidTransactionId;

		if (e->kind != SIFT_SEG_IMMUTABLE)
			continue;
		v[0] = Int64GetDatum(e->gen);
		v[1] = Int64GetDatum(e->ndocs);
		nulls[2] = !sift_seg_xstamp(e, &x);
		v[2] = TransactionIdGetDatum(x);
		tuplestore_putvalues(((ReturnSetInfo *) fcinfo->resultinfo)->setResult, ((ReturnSetInfo *) fcinfo->resultinfo)->setDesc, v, nulls);
	}
	index_close(index, NoLock);
	return (Datum) 0;
}
