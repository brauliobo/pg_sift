/*
 * col/f1/track/drop.c - the dependency between a sift_col index and its two track_changes triggers, and what removes them with the index (the lifecycle of the triggers is in track.c).
 *
 * The index depends on its triggers, and they do not depend on it: DROP INDEX CONCURRENTLY refuses to start once a transaction id is assigned, and deletes what depends on the index
 * first. An index nothing depends on drops, and the transaction that deletes it removes the triggers (gone_xact), or a worker does when the table is in use (remove_orphans). The triggers of an index of an earlier release depend on the index (until
 * ALTER EXTENSION UPDATE runs sift.col_track_convert()), and are found in that form too: the library does not wait for the update to know its own triggers. REINDEX CONCURRENTLY swaps the dependencies of the old and the
 * new index, so the triggers follow the index that stays.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "funcapi.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/skey.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/dependency.h"
#include "catalog/pg_class.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_trigger.h"
#include "libpq/pqsignal.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "postmaster/bgworker.h"
#include "storage/ipc.h"
#include "storage/latch.h"
#include "storage/lmgr.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "storage/procnumber.h"
#include "storage/spin.h"
#include "tcop/tcopprot.h"
#include "utils/acl.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "col/f1/am.h"
#include "col/keystore/keystore.h"
#include "core/inspect.h"
#include "core/depend.h"
#include "core/dispatch.h"
#include "core/memtrack.h"
#include "core/restrict.h"
#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#include "core/visibility/visibility.h"
#include "core/worker.h"

PG_FUNCTION_INFO_V1(sift_col_track_convert);

void
sift_col_track_delete_trigger(Oid trigger)
{
	ObjectAddress obj;

	ObjectAddressSet(obj, TriggerRelationId, trigger);
	sift_drop_object(&obj);
}

/*
 * The index a trigger serves: the one that depends on it. REINDEX CONCURRENTLY swaps what depends on the old index and on the new one before it drops the old, so the oid in the arguments (the one the trigger was made for)
 * names an index that is gone afterwards.
 */
static Oid
depends_index(Oid trigger)
{
	SiftDependScan scan;
	SiftDependEdge e;
	Oid			index = InvalidOid;

	sift_depend_scan_begin(&scan, TriggerRelationId, trigger, true);
	while (!OidIsValid(index) && sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
			index = e.rel;
	sift_depend_scan_end(&scan);
	return index;
}

/* The index that an earlier release made the trigger the dependent of: the library that is not yet followed by ALTER EXTENSION UPDATE finds its indexes so (sift.col_track_convert) */
static Oid
legacy_index(Oid trigger)
{
	SiftDependScan scan;
	SiftDependEdge e;
	Oid			index = InvalidOid;

	sift_depend_scan_begin(&scan, TriggerRelationId, trigger, false);
	while (!OidIsValid(index) && sift_depend_scan_next(&scan, &e))
		if (e.deptype == DEPENDENCY_AUTO && e.rel_subid == 0 && get_rel_relkind(e.rel) == RELKIND_INDEX)
			index = e.rel;
	sift_depend_scan_end(&scan);
	return index;
}

/*
 * The index a trigger serves: the one that depends on it, or the one an earlier release made it the dependent of (until ALTER EXTENSION UPDATE converts it). InvalidOid for a trigger
 * whose index is deleted: the transaction that deletes an index removes its triggers just before it commits, so its own later statements and the ones that run beside it fire a trigger with
 * no index behind it, and have nothing to do.
 */
Oid
sift_col_track_trigger_index(Oid trigger)
{
	Oid			index = depends_index(trigger);

	return OidIsValid(index) ? index : legacy_index(trigger);
}

typedef struct TrackTrigger
{
	Oid			oid;
	Oid			relid;			/* the table */
} TrackTrigger;

/* The triggers of track_changes in the database */
static List *
our_triggers(Oid funcoid)
{
	Relation	trel = table_open(TriggerRelationId, AccessShareLock);
	SysScanDesc scan = systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL);
	HeapTuple	tp;
	List	   *l = NIL;

	while (HeapTupleIsValid(tp = systable_getnext(scan)))
	{
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
		TrackTrigger *t;

		if (tg->tgfoid != funcoid)
			continue;
		t = palloc(sizeof(TrackTrigger));
		*t = (TrackTrigger) {.oid = tg->oid,.relid = tg->tgrelid};
		l = lappend(l, t);
	}
	systable_endscan(scan);
	table_close(trel, AccessShareLock);
	return l;
}

/* Those that no index serves: their index is deleted */
static List *
orphan_triggers(Oid funcoid)
{
	List	   *orphans = NIL;

	foreach_ptr(TrackTrigger, t, our_triggers(funcoid))
		if (!OidIsValid(sift_col_track_trigger_index(t->oid)))
			orphans = lappend(orphans, t);
	return orphans;
}

/* The first statement to load the library can already have passed the drop hook. */
static TimestampTz loaded_stmt;
/* PostgreSQL accepts one index per DROP INDEX CONCURRENTLY. Only that pair crosses internal commits. */
static Oid	concurrent_index;
static Oid	concurrent_heap;

static void gone_xact(XactEvent event, void *arg);

void
sift_col_track_dropping(Oid indexoid, Oid heapoid, bool concurrent)
{
	sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count));
	sift_drop_stats.events++;
	sift_cwbuf_arena_forget(indexoid);
	if (!concurrent)
	{
		sift_keystore_note_drop(heapoid);
		return;
	}
	concurrent_index = indexoid;
	concurrent_heap = heapoid;
	sift_drop_stats.deferred++;
	sift_xact_keep_for_statement(gone_xact);
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_drop_stats);

Datum
sift_test_col_drop_stats(PG_FUNCTION_ARGS)
{
	const SiftDropStats *s = &sift_drop_stats;
	TupleDesc	desc;
	Datum		values[] = {
		Int64GetDatum(s->events), Int64GetDatum(s->owners), Int64GetDatum(s->deferred),
		Int64GetDatum(s->unique_heaps), Int64GetDatum(s->cleanups), Int64GetDatum(s->runs),
		Int64GetDatum(s->temp_read), Int64GetDatum(s->temp_written),
		Int64GetDatum(s->queued + OidIsValid(concurrent_index)), Int64GetDatum(s->peak_bytes)
	};
	bool		nulls[lengthof(values)] = {false};

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (PG_GETARG_BOOL(0))
		sift_drop_stats = (SiftDropStats) {.queued = s->queued};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, values, nulls)));
}
#endif

/*
 * The libraries' background worker (sift_col_track_orphans_main) removes what the transaction could not: DROP TRIGGER takes the ACCESS EXCLUSIVE lock of the table, which waits for every
 * statement that holds it and keeps every new one waiting behind it, so a DROP INDEX CONCURRENTLY that took it would stop the table for as long as its longest reader (it waited for
 * those that began before it marked the index dead, and no longer). The transaction takes the lock only if it is free this instant (the table is often idle, that drop has just waited for it);
 * otherwise the triggers stay, with no index behind them (they do nothing, trigger_index), and one worker per database retries the short lock probe with bounded backoff until the table
 * clears or the retry window ends (if it stays busy past that, the next statement that fires one of the triggers asks again via sift_col_track_orphan_fired).
 */
#define ORPHAN_LOCK_TIMEOUT_MS	"20"
#define ORPHAN_SHM_NAME			"sift_col_orphans_1"
#define ORPHAN_SHM_SLOTS		64
#define ORPHAN_PENDING_XIDS		8
#define ORPHAN_RETRY_MAX_US		(INT64CONST(30) * USECS_PER_SEC)
#define ORPHAN_CLAIM_LEASE_US	(INT64CONST(30) * USECS_PER_SEC)
#define ORPHAN_NAP_START_MS		25
#define ORPHAN_NAP_CAP_MS		250

typedef struct OrphanDbSlot
{
	Oid			db;
	uint32		state;			/* 0 idle, 1 starting or running */
	int32		worker_pid;		/* 0 while starting or idle */
	int32		procno;			/* MyProcNumber + 1 while running, 0 otherwise */
	TimestampTz claim_ts;
	uint64		seq;
	TimestampTz fired_at;
	TransactionId xids[ORPHAN_PENDING_XIDS];
	int			nxids;
} OrphanDbSlot;

typedef struct OrphanShm
{
	slock_t		lock;
	OrphanDbSlot slots[ORPHAN_SHM_SLOTS];
} OrphanShm;

static void
orphan_shm_init(SIFT_DSM_INIT_ARGS)
{
	OrphanShm  *s = ptr;

	memset(s, 0, sizeof(*s));
	SpinLockInit(&s->lock);
}

static OrphanShm *
orphan_shm_get(void)
{
	static OrphanShm *shm;
	static bool unavailable;

	if (shm != NULL || unavailable)
		return shm;
	shm = sift_dsm_try(ORPHAN_SHM_NAME, sizeof(OrphanShm), orphan_shm_init);
	if (shm == NULL)
		unavailable = true;
	return shm;
}

/* Caller holds shm->lock. Returns NULL only if all ORPHAN_SHM_SLOTS are actively running. */
static OrphanDbSlot *
orphan_slot_locked(OrphanShm *shm, Oid db, TimestampTz now)
{
	OrphanDbSlot *free_slot = NULL;
	OrphanDbSlot *idle_slot = NULL;

	for (int i = 0; i < ORPHAN_SHM_SLOTS; i++)
	{
		OrphanDbSlot *s = &shm->slots[i];

		if (s->db == db)
			return s;
		if (s->db == InvalidOid && free_slot == NULL)
			free_slot = s;
		else if (idle_slot == NULL &&
				 (s->state == 0 || (s->worker_pid == 0 && now - s->claim_ts > ORPHAN_CLAIM_LEASE_US)))
			idle_slot = s;
	}
	if (free_slot == NULL)
		free_slot = idle_slot;
	if (free_slot != NULL)
	{
		memset(free_slot, 0, sizeof(*free_slot));
		free_slot->db = db;
	}
	return free_slot;
}

/* Caller holds shm->lock. Lookup-only variant for an existing database slot. */
static OrphanDbSlot *
orphan_slot_find_locked(OrphanShm *shm, Oid db)
{
	for (int i = 0; i < ORPHAN_SHM_SLOTS; i++)
		if (shm->slots[i].db == db)
			return &shm->slots[i];
	return NULL;
}

static void
ask_orphans(TransactionId xid)
{
	OrphanShm  *shm;
	OrphanDbSlot *slot;
	TimestampTz now;
	bool		valid_xid = TransactionIdIsValid(xid);
	bool		need_spawn = true;
	int32		wake_procno = 0;

	if (!IsUnderPostmaster)
		return;
	shm = orphan_shm_get();
	if (shm == NULL)
	{
		(void) sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum(xid));
		return;
	}
	now = GetCurrentTimestamp();
	SpinLockAcquire(&shm->lock);
	slot = orphan_slot_locked(shm, MyDatabaseId, now);
	if (slot != NULL)
	{
		if (slot->state != 0 && slot->worker_pid == 0 && now - slot->claim_ts > ORPHAN_CLAIM_LEASE_US)
			slot->state = 0;
		if (!valid_xid)
		{
			if (slot->state != 0 || now - slot->fired_at < (int64) sift_maintenance_naptime * 1000)
			{
				SpinLockRelease(&shm->lock);
				return;
			}
			slot->fired_at = now;
		}
		else
		{
			bool		queued = false;

			slot->seq++;
			if (slot->state != 0 && slot->nxids < ORPHAN_PENDING_XIDS)
			{
				slot->xids[slot->nxids++] = xid;
				queued = true;
			}
			if (slot->state != 0 && queued)
			{
				need_spawn = false;
				wake_procno = slot->procno;
			}
		}
		if (need_spawn && slot->state == 0)
		{
			slot->state = 1;
			slot->claim_ts = now;
			slot->worker_pid = 0;
			slot->procno = 0;
		}
		else if (need_spawn)
		{
			/* Fallback if xids[] filled while a worker is already running: let a second worker wait on xid and &tag */
			wake_procno = slot->procno;
		}
	}
	SpinLockRelease(&shm->lock);
	if (wake_procno > 0)
		sift_shm_wake(wake_procno - 1);
	if (!need_spawn)
		return;
	if (!sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum(xid)) && slot != NULL)
	{
		SpinLockAcquire(&shm->lock);
		if (slot->db == MyDatabaseId && slot->claim_ts == now && slot->worker_pid == 0)
			slot->state = 0;
		SpinLockRelease(&shm->lock);
	}
}

/* A trigger whose index is gone fired: ask for the worker at most once per naptime across the database */
void
sift_col_track_orphan_fired(void)
{
	if (RecoveryInProgress())
		return;
	ask_orphans(InvalidTransactionId);
}

/* Does the trigger still serve no index (it is looked at again under the lock of its table) */
static bool
still_orphan(Oid trigger, Oid funcoid)
{
	foreach_ptr(TrackTrigger, t, our_triggers(funcoid))
		if (t->oid == trigger)
			return !OidIsValid(sift_col_track_trigger_index(trigger));
	return false;
}

/* Drop any orphaned track_changes triggers on heapoid whose index no longer exists, without waiting on busy locks. */
bool
sift_col_track_clean_orphans(Oid heapoid)
{
	Oid			funcoid;
	Relation	trel;
	ScanKeyData key;
	SysScanDesc scan;
	HeapTuple	tp;
	List	   *orphans = NIL;
	bool		pushed = false;

	if (RecoveryInProgress() || !OidIsValid(funcoid = sift_col_track_function(true)))
		return true;
	trel = table_open(TriggerRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_trigger_tgrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(heapoid));
	scan = systable_beginscan(trel, TriggerRelidNameIndexId, true, NULL, 1, &key);
	while (HeapTupleIsValid(tp = systable_getnext(scan)))
	{
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);

		if (tg->tgfoid == funcoid && !OidIsValid(sift_col_track_trigger_index(tg->oid)))
			orphans = lappend_oid(orphans, tg->oid);
	}
	systable_endscan(scan);
	table_close(trel, AccessShareLock);
	if (orphans == NIL)
		return true;
	if (!sift_catalog_write_ok() || !ConditionalLockRelationOid(heapoid, AccessExclusiveLock))
	{
		list_free(orphans);
		sift_col_track_orphan_fired();
		return false;
	}
	if (!ActiveSnapshotSet())
	{
		PushActiveSnapshot(GetTransactionSnapshot());
		pushed = true;
	}
	foreach_oid(toid, orphans)
		if (still_orphan(toid, funcoid))
			sift_col_track_delete_trigger(toid);
	CommandCounterIncrement();
	if (pushed)
		PopActiveSnapshot();
	list_free(orphans);
	return true;
}

static void
remove_orphans(Oid funcoid)
{
	bool		later = false;

	if (!sift_catalog_write_ok())
	{
		if (orphan_triggers(funcoid) != NIL)
			ask_orphans(GetTopTransactionId());
		return;
	}
	foreach_ptr(TrackTrigger, t, orphan_triggers(funcoid))
	{
		if (!ConditionalLockRelationOid(t->relid, AccessExclusiveLock))
			later = true;
		else if (still_orphan(t->oid, funcoid))
			sift_col_track_delete_trigger(t->oid);
	}
	CommandCounterIncrement();
	if (later)
		ask_orphans(GetTopTransactionId());
}

static void
gone_xact(XactEvent event, void *arg)
{
	bool		deleted;
	bool		loading;
	Oid			funcoid;

	if (event == XACT_EVENT_ABORT)
		concurrent_index = concurrent_heap = InvalidOid;
	if (loaded_stmt != 0 && GetCurrentStatementStartTimestamp() != loaded_stmt)
		loaded_stmt = 0;
	if (!sift_xact_is_pre_end(event) || RecoveryInProgress())
		return;
	if (OidIsValid(concurrent_index) && !SearchSysCacheExists1(RELOID, ObjectIdGetDatum(concurrent_index)))
	{
		sift_xact_touch();
		sift_keystore_note_drop(concurrent_heap);
		concurrent_index = concurrent_heap = InvalidOid;
	}
	deleted = sift_keystore_finish_drops();
	loading = loaded_stmt != 0 && TransactionIdIsValid(GetTopTransactionIdIfAny());
	/* no function, no trigger of ours (an extension that is not at the release that has it yet) */
	if ((!deleted && !loading) || !OidIsValid(funcoid = sift_col_track_function(true)))
		return;
	/* the hook did not see the deletes of the statement that loaded the library: the triggers with no index tell */
	if (!deleted && orphan_triggers(funcoid) == NIL)
		return;
	SIFT_TEST_GATE(sift_test_drop_gate, 9);
	SIFT_TEST_MUTANT(2, return);
	remove_orphans(funcoid);
	CommandCounterIncrement();
}

/* Called when the library loads: a transaction that loads it may be the one that deletes an index, which the hook did not see */
void
sift_col_track_init(void)
{
	sift_xact_callback(gone_xact, NULL);
	if (IsTransactionState())
	{
		loaded_stmt = GetCurrentStatementStartTimestamp();
		sift_xact_keep_for_statement(gone_xact);
	}
}

/* One trigger, in a transaction of its own; false when the table stayed busy for the lock timeout */
static bool
drop_orphan(const TrackTrigger *t, Oid funcoid, MemoryContext cx)
{
	volatile bool done = true;

	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	PG_TRY();
	{
		SetConfigOption("lock_timeout", ORPHAN_LOCK_TIMEOUT_MS, PGC_SUSET, PGC_S_SESSION);
		LockRelationOid(t->relid, AccessExclusiveLock);
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		PushActiveSnapshot(GetTransactionSnapshot());
		if (still_orphan(t->oid, funcoid))
			sift_col_track_delete_trigger(t->oid);
		PopActiveSnapshot();
		CommitTransactionCommand();
	}
	PG_CATCH();
	{
		ErrorData  *err;

		MemoryContextSwitchTo(cx);
		err = CopyErrorData();
		if (err->sqlerrcode != ERRCODE_LOCK_NOT_AVAILABLE)
			PG_RE_THROW();
		FlushErrorState();
		FreeErrorData(err);
		AbortCurrentTransaction();
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		done = false;
	}
	PG_END_TRY();
	return done;
}

static MemoryContext orphan_pass_cx;

/* One pass over the orphans; true when none is left */
static bool
drop_orphans(Oid funcoid, MemoryContext cx)
{
	MemoryContext pass_cx = sift_mem_allocset_create(cx, "sift_col drop orphans");
	MemoryContext old = MemoryContextSwitchTo(pass_cx);
	volatile bool all = true;

	orphan_pass_cx = pass_cx;
	PG_TRY();
	{
		List	   *orphans;
		List	   *busy = NIL;

		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
		MemoryContextSwitchTo(pass_cx);
		orphans = orphan_triggers(funcoid);
		CommitTransactionCommand();
		MemoryContextSwitchTo(pass_cx);
		foreach_ptr(TrackTrigger, t, orphans)
		{
			if (list_member_oid(busy, t->relid))
				continue;
			if (!drop_orphan(t, funcoid, pass_cx))
			{
				MemoryContextSwitchTo(pass_cx);
				busy = lappend_oid(busy, t->relid);
				all = false;
			}
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		orphan_pass_cx = NULL;
		MemoryContextDelete(pass_cx);
	}
	PG_END_TRY();
	return all;
}

static bool orphan_worker_owns_slot;
static int	my_slot_idx = -1;

static void
orphan_worker_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused())
{
	OrphanShm  *shm;
	OrphanDbSlot *slot;

	if (orphan_pass_cx != NULL)
	{
		MemoryContext cx = orphan_pass_cx;

		orphan_pass_cx = NULL;
		if (CurrentMemoryContext == cx && cx->parent != NULL)
			MemoryContextSwitchTo(cx->parent);
		MemoryContextDelete(cx);
	}
	shm = orphan_shm_get();
	if (shm == NULL || !orphan_worker_owns_slot || my_slot_idx < 0)
		return;
	SpinLockAcquire(&shm->lock);
	slot = &shm->slots[my_slot_idx];
	if (slot->db == MyDatabaseId && slot->worker_pid == MyProcPid)
	{
		slot->worker_pid = 0;
		slot->procno = 0;
		slot->state = 0;
	}
	SpinLockRelease(&shm->lock);
	orphan_worker_owns_slot = false;
	my_slot_idx = -1;
}

/*
 * The removal of the triggers that the transaction of a DROP INDEX CONCURRENTLY left (remove_orphans). main_arg: the transaction to wait for, or none (a statement asked). One worker at a time
 * in a database: a worker asked by a statement leaves if another one is there, one asked by a drop waits for it, since the other may have looked before that drop committed.
 */
void
sift_col_track_orphans_main(Datum main_arg)
{
	TransactionId xid = DatumGetTransactionId(main_arg);
	MemoryContext cx = CurrentMemoryContext;
	LOCKTAG		tag;
	Oid			funcoid;
	OrphanShm  *shm = orphan_shm_get();
	OrphanDbSlot *slot = NULL;
	int			nap_ms = ORPHAN_NAP_START_MS;
	TimestampTz deadline;
	TransactionId pending[ORPHAN_PENDING_XIDS + 1];
	int			npending = 0;
	bool		first = true;
	uint64		last_seq = 0;

	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	SET_LOCKTAG_ADVISORY(tag, MyDatabaseId, 0x51F8, 1, 2);
	if (LockAcquire(&tag, ExclusiveLock, true, !TransactionIdIsValid(xid)) == LOCKACQUIRE_NOT_AVAIL)
	{
		bool		wait_claim = false;

		if (shm != NULL)
		{
			OrphanDbSlot *s;

			SpinLockAcquire(&shm->lock);
			s = orphan_slot_find_locked(shm, MyDatabaseId);
			wait_claim = s != NULL && s->state != 0 && s->worker_pid == 0;
			SpinLockRelease(&shm->lock);
		}
		if (!wait_claim)
		{
			CommitTransactionCommand();
			return;
		}
		(void) LockAcquire(&tag, ExclusiveLock, true, false);
	}
	sift_shm_register_before_exit(orphan_worker_exit, (Datum) 0);
	if (shm != NULL)
	{
		TimestampTz now = GetCurrentTimestamp();

		SpinLockAcquire(&shm->lock);
		slot = orphan_slot_locked(shm, MyDatabaseId, now);
		if (slot != NULL)
		{
			slot->state = 1;
			slot->worker_pid = MyProcPid;
			slot->procno = MyProcNumber + 1;
			my_slot_idx = (int) (slot - shm->slots);
			orphan_worker_owns_slot = true;
		}
		SpinLockRelease(&shm->lock);
	}
	funcoid = sift_col_track_function(true);
	CommitTransactionCommand();
	MemoryContextSwitchTo(cx);
	if (!OidIsValid(funcoid))
	{
		orphan_worker_exit(0, (Datum) 0);
		(void) LockRelease(&tag, ExclusiveLock, true);
		return;
	}

	if (TransactionIdIsValid(xid))
		pending[npending++] = xid;
	deadline = GetCurrentTimestamp() + ORPHAN_RETRY_MAX_US;
	for (;;)
	{
		uint64		seen_seq = 0;
		bool		all;
		TimestampTz now;

		if (shm != NULL && slot != NULL)
		{
			int			take;
			bool		new_work;

			SpinLockAcquire(&shm->lock);
			seen_seq = slot->seq;
			take = Min(slot->nxids, (int) lengthof(pending) - npending);
			if (take > 0)
			{
				memcpy(pending + npending, slot->xids, (size_t) take * sizeof(TransactionId));
				npending += take;
				slot->nxids = 0;
			}
			new_work = (!first && slot->seq != last_seq) || take > 0;
			last_seq = seen_seq;
			first = false;
			SpinLockRelease(&shm->lock);
			if (new_work)
			{
				nap_ms = ORPHAN_NAP_START_MS;
				deadline = GetCurrentTimestamp() + ORPHAN_RETRY_MAX_US;
			}
		}
		if (npending > 0)
		{
			StartTransactionCommand();
			for (int i = 0; i < npending; i++)
				if (TransactionIdIsNormal(pending[i]))
					XactLockTableWait(pending[i], NULL, NULL, XLTW_None);
			CommitTransactionCommand();
			MemoryContextSwitchTo(cx);
			npending = 0;
			nap_ms = ORPHAN_NAP_START_MS;
			deadline = GetCurrentTimestamp() + ORPHAN_RETRY_MAX_US;
		}

		all = drop_orphans(funcoid, cx);
		now = GetCurrentTimestamp();
		if (shm != NULL && slot != NULL)
		{
			bool		rerun;
			bool		done = false;

			ResetLatch(MyLatch);
			CHECK_FOR_INTERRUPTS();
			SpinLockAcquire(&shm->lock);
			rerun = slot->seq != seen_seq;
			if (!rerun && (all || now >= deadline))
			{
				slot->worker_pid = 0;
				slot->procno = 0;
				slot->state = 0;
				orphan_worker_owns_slot = false;
				my_slot_idx = -1;
				done = true;
			}
			SpinLockRelease(&shm->lock);
			if (done)
				break;
			if (rerun)
			{
				nap_ms = ORPHAN_NAP_START_MS;
				deadline = now + ORPHAN_RETRY_MAX_US;
				continue;
			}
		}
		else if (all || now >= deadline)
			break;

		sift_worker_nap(nap_ms);
		nap_ms = Min(nap_ms * 2, ORPHAN_NAP_CAP_MS);
	}
	(void) LockRelease(&tag, ExclusiveLock, true);
}

/*
 * sift.col_track_convert(): the update to 4.2.1 makes the index the dependent of its two triggers (they were the dependents of the index, which DROP INDEX CONCURRENTLY could not
 * drop). Returns the number of triggers converted; a second run finds none.
 */
Datum
sift_col_track_convert(PG_FUNCTION_ARGS)
{
	int			n = 0;

	sift_require_writable("sift.col_track_convert()");
	if (!superuser())
		ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("must be superuser to convert the triggers of track_changes")));
	foreach_ptr(TrackTrigger, t, our_triggers(sift_col_track_function(false)))
	{
		Oid			index;

		/* the lock of the DDL that deletes or rebuilds an index (DROP INDEX with or without CONCURRENTLY, REINDEX): it has finished or is waited for, and what it deleted is not read below */
		LockRelationOid(t->relid, ShareUpdateExclusiveLock);
		index = legacy_index(t->oid);

		if (OidIsValid(index))
		{
			ObjectAddress trig,
						idx;

			sift_undepend(TriggerRelationId, t->oid, DEPENDENCY_AUTO, RelationRelationId, index);
			ObjectAddressSet(trig, TriggerRelationId, t->oid);
			ObjectAddressSet(idx, RelationRelationId, index);
			sift_depend(&idx, &trig, DEPENDENCY_NORMAL);
			n++;
		}
	}
	PG_RETURN_INT32(n);
}

