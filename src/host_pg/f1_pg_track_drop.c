/*
 * src/host_pg/f1_pg_track_drop.c - PostgreSQL deferred drop and tracking trampolines for Format 1.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "core/bounds.h"
#include "access/xlog.h"
#include "catalog/dependency.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_trigger.h"
#include "storage/latch.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "storage/procnumber.h"
#include "storage/spin.h"
#include "utils/acl.h"
#include "utils/guc.h"
#include "col/keystore/keystore.h"
#include "col/track_hear.h"
#include "core/depend.h"
#include "core/shm/dsmreg.h"
#include "core/shm/port.h"
#include "core/worker.h"
#include "access/visibilitymap.h"
#include "catalog/pg_inherits.h"
#include "commands/trigger.h"
#include "partitioning/partdesc.h"
#include "utils/partcache.h"
#include "agg/stats.h"
#include "col/am/track.h"
#include "col/f1/build.h"
#include "core/catmemo.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/test_phase.h"
PG_FUNCTION_INFO_V1(sift_col_track_convert);
typedef struct TrackTriggerC {
	Oid oid;
	Oid relid;
} TrackTriggerC;
#define ORPHAN_LOCK_TIMEOUT_MS	"20"
#define ORPHAN_SHM_NAME			"sift_col_orphans_1"
#define ORPHAN_SHM_SLOTS		64
#define ORPHAN_PENDING_XIDS		8
#define ORPHAN_CLAIM_LEASE_US	(INT64CONST(30) * USECS_PER_SEC)
typedef struct OrphanDbSlot {
	Oid			db;
	uint32		state;
	int32		worker_pid;
	int32		procno;
	TimestampTz claim_ts;
	uint64		seq;
	TimestampTz fired_at;
	TransactionId xids[ORPHAN_PENDING_XIDS];
	int			nxids;
} OrphanDbSlot;
typedef struct OrphanShm {
	slock_t lock;
	OrphanDbSlot slots[ORPHAN_SHM_SLOTS];
} OrphanShm;
static void orphan_shm_init(SIFT_DSM_INIT_ARGS) {
	OrphanShm *s = ptr;
	memset(s, 0, sizeof(*s));
	SpinLockInit(&s->lock);
}
static OrphanShm *orphan_shm_get(void) {
	static OrphanShm *shm;
	static bool unavailable;
	if (shm != NULL || unavailable)
		return shm;
	shm = sift_dsm_try(ORPHAN_SHM_NAME, sizeof(OrphanShm), orphan_shm_init);
	if (shm == NULL)
		unavailable = true;
	return shm;
}
static OrphanDbSlot *orphan_slot_locked(OrphanShm *shm, Oid db, TimestampTz now) {
	OrphanDbSlot *free_slot = NULL, *idle_slot = NULL;
	for (int i = 0; i < ORPHAN_SHM_SLOTS; i++) {
		OrphanDbSlot *s = &shm->slots[i];
		if (s->db == db)
			return s;
		if (s->db == InvalidOid && free_slot == NULL)
			free_slot = s;
		else if (idle_slot == NULL && (s->state == 0 || (s->worker_pid == 0 && now - s->claim_ts > ORPHAN_CLAIM_LEASE_US)))
			idle_slot = s;
	}
	if (free_slot == NULL)
		free_slot = idle_slot;
	if (free_slot != NULL) {
		memset(free_slot, 0, sizeof(*free_slot));
		free_slot->db = db;
	}
	return free_slot;
}
static OrphanDbSlot *orphan_slot_find_locked(OrphanShm *shm, Oid db) {
	for (int i = 0; i < ORPHAN_SHM_SLOTS; i++)
		if (shm->slots[i].db == db)
			return &shm->slots[i];
	return NULL;
}
static List *r3_our_triggers(Oid funcoid) {
	Relation trel = table_open(TriggerRelationId, AccessShareLock);
	SysScanDesc scan = systable_beginscan(trel, InvalidOid, false, NULL, 0, NULL);
	HeapTuple tp;
	List *l = NIL;
	while (HeapTupleIsValid(tp = systable_getnext(scan))) {
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
		if (tg->tgfoid == funcoid) {
			TrackTriggerC *t = palloc(sizeof(TrackTriggerC));
			*t = (TrackTriggerC){tg->oid, tg->tgrelid};
			l = lappend(l, t);
		}
	}
	systable_endscan(scan);
	table_close(trel, AccessShareLock);
	return l;
}
static bool r3_still_orphan(Oid trigger, Oid funcoid) {
	foreach_ptr(TrackTriggerC, t, r3_our_triggers(funcoid))
		if (t->oid == trigger)
			return !OidIsValid(sift_col_track_trigger_index(trigger));
	return false;
}
static void r3_gone_xact_cb(XactEvent event, void *arg) { SIFT_RS_CALL(NULL, (sift_rs_col_track_gone_xact((int) event, &_sift_eb))); }
SiftStatus sift_r3_drop_delete_trigger(Oid trigger, SiftErrBuf *eb) {
	CF_TRY(eb,
		ObjectAddress obj;
		ObjectAddressSet(obj, TriggerRelationId, trigger);
		sift_drop_object(&obj);
	);
}
SiftStatus sift_r3_drop_on_dropping(Oid indexoid, Oid heapoid, bool concurrent, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_phase_visit(sift_resource_id(col_index_retire, col_track_dropping_visits, count));
		sift_drop_stats.events++;
		sift_cwbuf_arena_forget(indexoid);
		if (!concurrent)
			sift_keystore_note_drop(heapoid);
		else {
			sift_drop_stats.deferred++;
			sift_xact_keep_for_statement(r3_gone_xact_cb);
		}
	);
}
SiftStatus sift_r3_drop_ask_orphans(TransactionId xid, SiftErrBuf *eb) {
	CF_TRY(eb,
		OrphanShm *shm;
		OrphanDbSlot *slot;
		TimestampTz now;
		bool valid_xid = TransactionIdIsValid(xid), need_spawn = true;
		int32 wake_procno = 0;
		if (IsUnderPostmaster) {
			shm = orphan_shm_get();
			if (shm == NULL) {
				(void) sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum(xid));
			}
			else {
				bool bail = false;
				now = GetCurrentTimestamp();
				SpinLockAcquire(&shm->lock);
				slot = orphan_slot_locked(shm, MyDatabaseId, now);
				if (slot != NULL) {
					if (slot->state != 0 && slot->worker_pid == 0 && now - slot->claim_ts > ORPHAN_CLAIM_LEASE_US)
						slot->state = 0;
					if (!valid_xid) {
						if (slot->state != 0 || now - slot->fired_at < (int64) sift_maintenance_naptime * 1000)
							bail = true;
						else
							slot->fired_at = now;
					}
					else {
						bool queued = false;
						slot->seq++;
						if (slot->state != 0 && slot->nxids < ORPHAN_PENDING_XIDS) {
							slot->xids[slot->nxids++] = xid;
							queued = true;
						}
						if (slot->state != 0 && queued) {
							need_spawn = false;
							wake_procno = slot->procno;
						}
					}
					if (!bail) {
						if (need_spawn && slot->state == 0) {
							slot->state = 1;
							slot->claim_ts = now;
							slot->worker_pid = 0;
							slot->procno = 0;
						} else if (need_spawn)
							wake_procno = slot->procno;
					}
				}
				SpinLockRelease(&shm->lock);
				if (!bail) {
					if (wake_procno > 0)
						sift_shm_wake(wake_procno - 1);
					if (need_spawn && !sift_worker_register(SIFT_WK_COL_ORPHANS, sift_worker_subject_db(), TransactionIdGetDatum(xid)) && slot != NULL) {
						SpinLockAcquire(&shm->lock);
						if (slot->db == MyDatabaseId && slot->claim_ts == now && slot->worker_pid == 0)
							slot->state = 0;
						SpinLockRelease(&shm->lock);
					}
				}
			}
		}
	);
}
SiftStatus sift_r3_drop_track_func(bool missing_ok, Oid *out_oid, SiftErrBuf *eb) { CF_TRY(eb, *out_oid = sift_col_track_function(missing_ok)); }
SiftStatus sift_r3_drop_list_orphans(Oid funcoid, Oid heapoid_filter, TrackTriggerC **out_arr, int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		List *l = NIL;
		int n = 0;
		TrackTriggerC *arr = NULL;
		if (OidIsValid(heapoid_filter)) {
			Relation trel;
			SysScanDesc scan = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, heapoid_filter, &trel);
			HeapTuple tp;
			while (HeapTupleIsValid(tp = systable_getnext(scan))) {
				Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
				if (tg->tgfoid == funcoid && !OidIsValid(sift_col_track_trigger_index(tg->oid))) {
					TrackTriggerC *t = palloc(sizeof(TrackTriggerC));
					*t = (TrackTriggerC){tg->oid, tg->tgrelid};
					l = lappend(l, t);
				}
			}
			systable_endscan(scan);
			table_close(trel, AccessShareLock);
		}
		else {
			foreach_ptr(TrackTriggerC, t, r3_our_triggers(funcoid))
				if (!OidIsValid(sift_col_track_trigger_index(t->oid)))
					l = lappend(l, t);
		}
		n = list_length(l);
		if (n > 0) {
			arr = palloc((size_t) n * sizeof(TrackTriggerC));
			int i = 0;
			foreach_ptr(TrackTriggerC, t, l)
				arr[i++] = *t;
		}
		*out_arr = arr;
		*out_n = n;
	);
}
SiftStatus sift_r3_drop_clean_heap_orphans(Oid heapoid, Oid funcoid, const Oid *oids, int n, bool *out_clean, SiftErrBuf *eb) {
	CF_TRY(eb,
		bool pushed = false;
		if (!sift_catalog_write_ok() || !ConditionalLockRelationOid(heapoid, AccessExclusiveLock)) {
			*out_clean = false;
		} else {
			if (!ActiveSnapshotSet()) {
				PushActiveSnapshot(GetTransactionSnapshot());
				pushed = true;
			}
			for (int i = 0; i < n; i++)
				if (r3_still_orphan(oids[i], funcoid))
					sift_col_track_delete_trigger(oids[i]);
			CommandCounterIncrement();
			if (pushed)
				PopActiveSnapshot();
			*out_clean = true;
		}
	);
}
SiftStatus sift_r3_drop_cond_lock_delete(Oid relid, Oid trig_oid, Oid funcoid, bool *out_locked, SiftErrBuf *eb) {
	CF_TRY(eb,
		if (!ConditionalLockRelationOid(relid, AccessExclusiveLock))
			*out_locked = false;
		else {
			*out_locked = true;
			if (r3_still_orphan(trig_oid, funcoid))
				sift_col_track_delete_trigger(trig_oid);
		}
	);
}
SiftStatus sift_r3_drop_cci(SiftErrBuf *eb) {
	CF_TRY(eb, CommandCounterIncrement());
}
SiftStatus sift_r3_drop_top_xid(uint32 *out_xid, SiftErrBuf *eb) {
	CF_TRY(eb, *out_xid = GetTopTransactionId());
}
uint32 sift_r3_drop_top_xid_if_any(void) { return GetTopTransactionIdIfAny(); }
int64 sift_r3_drop_stmt_start_ts(void) { return (int64) GetCurrentStatementStartTimestamp(); }
bool sift_r3_drop_xact_is_pre_end(int event) { return sift_xact_is_pre_end((XactEvent) event); }
SiftStatus sift_r3_drop_rel_exists(Oid oid, bool *out_exists, SiftErrBuf *eb) { CF_TRY(eb, *out_exists = SearchSysCacheExists1(RELOID, ObjectIdGetDatum(oid))); }
SiftStatus sift_r3_drop_finish_concurrent(Oid heapoid, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_touch();
		sift_keystore_note_drop(heapoid);
	);
}
SiftStatus sift_r3_drop_finish_keystore(bool *out_deleted, SiftErrBuf *eb) { CF_TRY(eb, *out_deleted = sift_keystore_finish_drops()); }
SiftStatus sift_r3_drop_test_gate_and_mutant(bool *out_skip, SiftErrBuf *eb) {
	CF_TRY(eb,
		*out_skip = false;
		SIFT_TEST_GATE(sift_test_drop_gate, 9);
		SIFT_TEST_MUTANT(2, *out_skip = true);
	);
}
SiftStatus sift_r3_drop_init_callbacks(bool *out_in_xact, int64 *out_stmt_ts, SiftErrBuf *eb) {
	CF_TRY(eb,
		sift_xact_callback(r3_gone_xact_cb, NULL);
		*out_in_xact = IsTransactionState();
		if (*out_in_xact) {
			*out_stmt_ts = (int64) GetCurrentStatementStartTimestamp();
			sift_xact_keep_for_statement(r3_gone_xact_cb);
		} else
			*out_stmt_ts = 0;
	);
}
static bool r3_orphan_worker_owns_slot;
static int r3_my_slot_idx = -1;
static LOCKTAG r3_worker_tag;
static MemoryContext r3_worker_cx;
static void r3_orphan_worker_exit(int code pg_attribute_unused(), Datum arg pg_attribute_unused()) {
	OrphanShm *shm = orphan_shm_get();
	if (shm == NULL || !r3_orphan_worker_owns_slot || r3_my_slot_idx < 0)
		return;
	SpinLockAcquire(&shm->lock);
	if (shm->slots[r3_my_slot_idx].db == MyDatabaseId && shm->slots[r3_my_slot_idx].worker_pid == MyProcPid) {
		shm->slots[r3_my_slot_idx].worker_pid = 0;
		shm->slots[r3_my_slot_idx].procno = 0;
		shm->slots[r3_my_slot_idx].state = 0;
	}
	SpinLockRelease(&shm->lock);
	r3_orphan_worker_owns_slot = false;
	r3_my_slot_idx = -1;
}
SiftStatus sift_r3_drop_worker_enter(TransactionId xid, bool *out_run, Oid *out_funcoid, void **out_slot, SiftErrBuf *eb) {
	CF_TRY(eb,
		OrphanShm *shm = orphan_shm_get();
		OrphanDbSlot *slot = NULL;
		Oid funcoid;
		bool acquired = true;
		r3_worker_cx = CurrentMemoryContext;
		*out_run = false;
		*out_funcoid = InvalidOid;
		*out_slot = NULL;
		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
		SET_LOCKTAG_ADVISORY(r3_worker_tag, MyDatabaseId, 0x51F8, 1, 2);
		if (LockAcquire(&r3_worker_tag, ExclusiveLock, true, !TransactionIdIsValid(xid)) == LOCKACQUIRE_NOT_AVAIL) {
			bool wait_claim = false;
			if (shm != NULL) {
				SpinLockAcquire(&shm->lock);
				OrphanDbSlot *s = orphan_slot_find_locked(shm, MyDatabaseId);
				wait_claim = s != NULL && s->state != 0 && s->worker_pid == 0;
				SpinLockRelease(&shm->lock);
			}
			if (!wait_claim) {
				CommitTransactionCommand();
				acquired = false;
			} else
				(void) LockAcquire(&r3_worker_tag, ExclusiveLock, true, false);
		}
		if (acquired) {
			sift_shm_register_before_exit(r3_orphan_worker_exit, (Datum) 0);
			if (shm != NULL) {
				TimestampTz now = GetCurrentTimestamp();
				SpinLockAcquire(&shm->lock);
				slot = orphan_slot_locked(shm, MyDatabaseId, now);
				if (slot != NULL) {
					slot->state = 1;
					slot->worker_pid = MyProcPid;
					slot->procno = MyProcNumber + 1;
					r3_my_slot_idx = (int) (slot - shm->slots);
					r3_orphan_worker_owns_slot = true;
				}
				SpinLockRelease(&shm->lock);
			}
			funcoid = sift_col_track_function(true);
			CommitTransactionCommand();
			MemoryContextSwitchTo(r3_worker_cx);
			if (!OidIsValid(funcoid)) {
				r3_orphan_worker_exit(0, (Datum) 0);
				(void) LockRelease(&r3_worker_tag, ExclusiveLock, true);
			} else {
				*out_run = true;
				*out_funcoid = funcoid;
				*out_slot = slot;
			}
		}
	);
}
void sift_r3_drop_worker_take_work(void *slot_p, bool first, uint64 *last_seq, uint64 *seen_seq, uint32 *out_xids, int max_xids, int *out_nxids, bool *out_new_work) {
	OrphanShm *shm = orphan_shm_get();
	OrphanDbSlot *slot = (OrphanDbSlot *) slot_p;
	int take = 0;
	SpinLockAcquire(&shm->lock);
	*seen_seq = slot->seq;
	take = Min(slot->nxids, max_xids);
	if (take > 0) {
		memcpy(out_xids, slot->xids, (size_t) take * sizeof(TransactionId));
		slot->nxids = 0;
	}
	*out_new_work = (!first && slot->seq != *last_seq) || take > 0;
	*last_seq = *seen_seq;
	*out_nxids = take;
	SpinLockRelease(&shm->lock);
}
SiftStatus sift_r3_drop_worker_wait_xids(const uint32 *xids, int nxids, SiftErrBuf *eb) {
	CF_TRY(eb,
		StartTransactionCommand();
		for (int i = 0; i < nxids; i++)
			if (TransactionIdIsNormal(xids[i]))
				XactLockTableWait(xids[i], NULL, NULL, XLTW_None);
		CommitTransactionCommand();
		MemoryContextSwitchTo(r3_worker_cx);
	);
}
SiftStatus sift_r3_drop_worker_list_orphans_tx(Oid funcoid, TrackTriggerC **out_arr, int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		SetCurrentStatementStartTimestamp();
		StartTransactionCommand();
		List *l = NIL;
		foreach_ptr(TrackTriggerC, t, r3_our_triggers(funcoid))
			if (!OidIsValid(sift_col_track_trigger_index(t->oid)))
				l = lappend(l, t);
		int n = list_length(l);
		TrackTriggerC *arr = n > 0 ? MemoryContextAlloc(r3_worker_cx, (size_t) n * sizeof(TrackTriggerC)) : NULL;
		int i = 0;
		foreach_ptr(TrackTriggerC, t, l)
			arr[i++] = *t;
		CommitTransactionCommand();
		MemoryContextSwitchTo(r3_worker_cx);
		*out_arr = arr;
		*out_n = n;
	);
}
static bool
r3_drop_worker_drop_one_inner(Oid trig_oid, Oid relid, Oid funcoid) {
	volatile bool done = true;
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	SIFT_PG_TRY_QUIET();
	{
		SetConfigOption("lock_timeout", ORPHAN_LOCK_TIMEOUT_MS, PGC_SUSET, PGC_S_SESSION);
		LockRelationOid(relid, AccessExclusiveLock);
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		PushActiveSnapshot(GetTransactionSnapshot());
		if (r3_still_orphan(trig_oid, funcoid))
			sift_col_track_delete_trigger(trig_oid);
		PopActiveSnapshot();
		CommitTransactionCommand();
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo(r3_worker_cx);
		ErrorData  *err = CopyErrorData();
		if (err->sqlerrcode != ERRCODE_LOCK_NOT_AVAILABLE)
			PG_RE_THROW();
		FlushErrorState();
		FreeErrorData(err);
		AbortCurrentTransaction();
		SetConfigOption("lock_timeout", "0", PGC_SUSET, PGC_S_SESSION);
		done = false;
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(r3_worker_cx);
	return done;
}
SiftStatus sift_r3_drop_worker_drop_one(Oid trig_oid, Oid relid, Oid funcoid, bool *out_done, SiftErrBuf *eb) { CF_TRY(eb, *out_done = r3_drop_worker_drop_one_inner(trig_oid, relid, funcoid)); }
SiftStatus sift_r3_drop_worker_check_done(void *slot_p, uint64 seen_seq, bool all, bool expired, bool *out_done, bool *out_rerun, SiftErrBuf *eb) {
	CF_TRY(eb,
		OrphanShm *shm = orphan_shm_get();
		OrphanDbSlot *slot = (OrphanDbSlot *) slot_p;
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
		SpinLockAcquire(&shm->lock);
		*out_rerun = slot->seq != seen_seq;
		*out_done = false;
		if (!*out_rerun && (all || expired)) {
			slot->worker_pid = 0;
			slot->procno = 0;
			slot->state = 0;
			r3_orphan_worker_owns_slot = false;
			r3_my_slot_idx = -1;
			*out_done = true;
		}
		SpinLockRelease(&shm->lock);
	);
}
SiftStatus sift_r3_drop_worker_nap(int nap_ms, SiftErrBuf *eb) {
	CF_TRY(eb, sift_worker_nap(nap_ms));
}
SiftStatus sift_r3_drop_worker_leave(SiftErrBuf *eb) {
	CF_TRY(eb, (void) LockRelease(&r3_worker_tag, ExclusiveLock, true));
}
SiftStatus sift_r3_drop_convert_impl(int *out_n, SiftErrBuf *eb) {
	CF_TRY(eb,
		int n = 0;
		sift_require_writable("sift.col_track_convert()");
		if (!superuser())
			ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_PRIVILEGE), errmsg("must be superuser to convert the triggers of track_changes")));
		foreach_ptr(TrackTriggerC, t, r3_our_triggers(sift_col_track_function(false))) {
			LockRelationOid(t->relid, ShareUpdateExclusiveLock);
			Oid idx = sift_col_track_legacy_trigger_index(t->oid);
			if (OidIsValid(idx)) {
				ObjectAddress trig, idxa;
				sift_undepend(TriggerRelationId, t->oid, DEPENDENCY_AUTO, RelationRelationId, idx);
				ObjectAddressSet(trig, TriggerRelationId, t->oid);
				ObjectAddressSet(idxa, RelationRelationId, idx);
				sift_depend(&idxa, &trig, DEPENDENCY_NORMAL);
				n++;
			}
		}
		*out_n = n;
	);
}
void sift_col_track_delete_trigger(Oid trigger) { SIFT_RS_CALL(NULL, (sift_rs_col_track_delete_trigger(trigger, &_sift_eb))); }
void sift_col_track_dropping(Oid indexoid, Oid heapoid, bool concurrent) { SIFT_RS_CALL(NULL, (sift_rs_col_track_dropping(indexoid, heapoid, concurrent, &_sift_eb))); }
void sift_col_track_orphan_fired(void) { SIFT_RS_CALL(NULL, (sift_rs_col_track_orphan_fired(&_sift_eb))); }
bool sift_col_track_clean_orphans(Oid heapoid) {
	CF_RET(NULL, bool, false, sift_rs_col_track_clean_orphans(heapoid,&_cf_o, &_sift_eb));
}
void sift_col_track_init(void) { SIFT_RS_CALL(NULL, (sift_rs_col_track_init(&_sift_eb))); }
void sift_col_track_orphans_main(Datum main_arg) { SIFT_RS_CALL(NULL, (sift_rs_col_track_orphans_main(DatumGetTransactionId(main_arg), &_sift_eb))); }
Datum sift_col_track_convert(PG_FUNCTION_ARGS) {
	int n = 0;
	SIFT_RS_CALL(NULL, (sift_rs_col_track_convert(&n, &_sift_eb)));
	PG_RETURN_INT32(n);
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_drop_stats);
Datum sift_test_col_drop_stats(PG_FUNCTION_ARGS) {
	const SiftDropStats *s = &sift_drop_stats;
	TupleDesc desc;
	Datum values[] = {
		Int64GetDatum(s->events), Int64GetDatum(s->owners), Int64GetDatum(s->deferred),
		Int64GetDatum(s->unique_heaps), Int64GetDatum(s->cleanups), Int64GetDatum(s->runs),
		Int64GetDatum(s->temp_read), Int64GetDatum(s->temp_written),
		Int64GetDatum(s->queued + sift_rs_col_track_concurrent_valid()), Int64GetDatum(s->peak_bytes)
	};
	bool nulls[lengthof(values)] = {false};
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	if (PG_GETARG_BOOL(0))
		sift_drop_stats = (SiftDropStats){.queued = s->queued};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, values, nulls)));
}
#endif
typedef struct TrackTriggerEventC {
	bool		called_as_trigger;
	bool		fired_after;
	bool		fired_for_row;
	bool		fired_by_insert;
	bool		fired_by_update;
	bool		has_oldtable;
	bool		hot_new;
	bool		trig_is_heap_only;
	Oid			tg_oid;
	Oid			tg_relid;
	uint32		trig_blk;
	uint16		trig_off;
	uint16		_pad0;
	void	   *tg_relation;
	void	   *tg_trigtuple;
	void	   *tg_oldtable;
	const void *tg_updatedcols;
} TrackTriggerEventC;
extern SiftStatus sift_rs_col_f1_track_old_rows(const TrackTriggerEventC *ev, SiftErrBuf *eb);
Datum sift_col_f1_track_old_rows(PG_FUNCTION_ARGS) {
	TriggerData *td = CALLED_AS_TRIGGER(fcinfo) ? (TriggerData *) fcinfo->context : NULL;
	TrackTriggerEventC ev = {0};
	if (td != NULL) {
		ev.called_as_trigger = true;
		ev.fired_after = TRIGGER_FIRED_AFTER(td->tg_event);
		ev.fired_for_row = TRIGGER_FIRED_FOR_ROW(td->tg_event);
		ev.fired_by_insert = TRIGGER_FIRED_BY_INSERT(td->tg_event);
		ev.fired_by_update = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		ev.has_oldtable = td->tg_oldtable != NULL;
		ev.hot_new = ev.fired_for_row && ev.fired_by_update && td->tg_newtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_newtuple->t_data);
		ev.trig_is_heap_only = ev.fired_for_row && td->tg_trigtuple != NULL && HeapTupleHeaderIsHeapOnly(td->tg_trigtuple->t_data);
		ev.tg_oid = td->tg_trigger->tgoid;
		ev.tg_relid = RelationGetRelid(td->tg_relation);
		if (ev.fired_for_row && td->tg_trigtuple != NULL && ItemPointerIsValid(&td->tg_trigtuple->t_self)) {
			ev.trig_blk = ItemPointerGetBlockNumber(&td->tg_trigtuple->t_self);
			ev.trig_off = ItemPointerGetOffsetNumber(&td->tg_trigtuple->t_self);
		}
		ev.tg_relation = td->tg_relation;
		ev.tg_trigtuple = td->tg_trigtuple;
		ev.tg_oldtable = td->tg_oldtable;
		ev.tg_updatedcols = td->tg_updatedcols;
	}
	SIFT_RS_CALL(NULL, (sift_rs_col_f1_track_old_rows(&ev, &_sift_eb)));
	return PointerGetDatum(NULL);
}
bool sift_col_track_rearm(Relation index, Relation heap) {
	bool r = false;
	Assert(CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true));
	SIFT_RS_CALL(NULL, (sift_rs_col_track_rearm(index, heap, &r, &_sift_eb)));
	return r;
}
void sift_col_track_rechain(Oid relid) { SIFT_RS_CALL(NULL, (sift_rs_col_track_rechain(relid, &_sift_eb))); }
void sift_col_f1_track_reconcile(Relation index) { SIFT_RS_CALL(NULL, (sift_rs_col_f1_track_reconcile(index, &_sift_eb))); }
bool sift_col_track_own(const SiftTombLog *log) { return sift_rs_col_track_own(log); }
bool sift_col_track_ok_log(Relation index, Relation heap, Snapshot snap, SiftTombLog *log) {
	CF_RET(NULL, bool, false, sift_rs_col_track_ok_log(index, heap, snap, log,&_cf_o, &_sift_eb));
}
bool sift_col_track_ok(Relation index, Relation heap, Snapshot snap) {
	CF_RET(NULL, bool, false, sift_rs_col_track_ok(index, heap, snap,&_cf_o, &_sift_eb));
}
bool sift_col_track_incomplete(Relation index) {
	CF_RET(NULL, bool, false, sift_rs_col_track_incomplete(index,&_cf_o, &_sift_eb));
}
Datum sift_col_f1_tracking(PG_FUNCTION_ARGS) {
	Relation index = sift_col_open_inspect(PG_GETARG_OID(0), NULL), heap;
	bool vals[4] = {false};
	Datum v[4];
	bool nulls[4] = {false};
	SIFT_COL_OPEN_GATE();
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	SIFT_RS_CALL(NULL, (sift_rs_col_f1_tracking(index, heap, vals, &_sift_eb)));
	for (int i = 0; i < 4; i++)
		v[i] = BoolGetDatum(vals[i]);
	table_close(heap, NoLock);
	index_close(index, NoLock);
	PG_RETURN_DATUM(sift_result_row(fcinfo, v, nulls));
}
