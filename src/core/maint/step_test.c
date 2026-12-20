/*
 * core/maint/step_test.c - test-only SQL functions of the queue of the background maintenance (core/maint/sched.h), compiled only with SIFT_TESTING and registered by the pg_sift_test extension:
 * sift._test_maint_enqueue(index, kind) puts a request in the queue as a trigger does and says what became of it, sift._test_maint_stats() reads the counters of the queue.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "executor/instrument.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "storage/latch.h"
#include "storage/lmgr.h"
#include "storage/shmem.h"
#include "tcop/tcopprot.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"
#include "utils/builtins.h"
#include "utils/timestamp.h"

#include "core/derived.h"
#include "core/inspect.h"
#include "core/maint/sched.h"
#include "core/shm/dsmreg.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/worker.h"

extern void sift_test_maint_snapshot_gate(SiftMaintKind kind);

void
sift_test_maint_snapshot_gate(SiftMaintKind kind)
{
	if (sift_test_phase_gate == 0)
		return;
	if (kind == SIFT_MK_SLAB_FLUSH)
	{
		/* A cached catalog snapshot can advertise xmin independently of the flush snapshot. */
		InvalidateCatalogSnapshot();
		sift_test_phase_wait(SIFT_TEST_PHASE_MAINT_SLAB_SNAPSHOT);
	}
	else if (kind == SIFT_MK_QUARANTINE_MARK && !ActiveSnapshotSet())
		sift_test_phase_wait(SIFT_TEST_PHASE_QUARANTINE_NO_SNAPSHOT);
}

PG_FUNCTION_INFO_V1(sift_test_maint_enqueue);
PG_FUNCTION_INFO_V1(sift_test_maint_enqueue_ex);
PG_FUNCTION_INFO_V1(sift_test_maint_enqueue_part);
PG_FUNCTION_INFO_V1(sift_test_maint_idle_diag);
PG_FUNCTION_INFO_V1(sift_test_maint_stats);
PG_FUNCTION_INFO_V1(sift_test_maint_rel_stats);
PG_FUNCTION_INFO_V1(sift_test_maint_part_attempts);
PG_FUNCTION_INFO_V1(sift_test_maint_can_write);
PG_FUNCTION_INFO_V1(sift_test_maint_budgeted_step);
PG_FUNCTION_INFO_V1(sift_test_maint_step_spent);
PG_FUNCTION_INFO_V1(sift_test_maint_queue_diag);
PG_FUNCTION_INFO_V1(sift_test_worker_slots);
PG_FUNCTION_INFO_V1(sift_test_maint_workers_hold);
PG_FUNCTION_INFO_V1(sift_test_maint_workers);
PG_FUNCTION_INFO_V1(sift_test_maint_rescan);

PG_FUNCTION_INFO_V1(sift_test_maint_delay);
PG_FUNCTION_INFO_V1(sift_test_maint_build);
PG_FUNCTION_INFO_V1(sift_test_exhaust_main_shmem);

static TimestampTz
delayed_now(void)
{
	return GetCurrentTimestamp() + SIFT_MAINT_DEFER_US + USECS_PER_SEC;
}

Datum
sift_test_maint_delay(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintHost host = sift_maint_server_host;
	SiftMaintReq req = {.db = MyDatabaseId,.rel = PG_GETARG_OID(0),.kind = SIFT_MK_SLAB_FLUSH,.tier = SIFT_TIER_P0};
	SiftMaintClaim claim;

	if (m == NULL || sift_maint_enqueue(m, &host, &req) != SIFT_ENQ_QUEUED ||
		!sift_maint_claim(m, &host, MyDatabaseId, true, &claim))
		elog(ERROR, "the test could not claim its maintenance request");
	host.now = delayed_now;
	if (!sift_maint_complete(m, &host, &claim, SIFT_MSTEP_FAILED))
		elog(ERROR, "the test could not defer its maintenance request");
	sift_maint_wake_here();
	PG_RETURN_VOID();
}

Datum
sift_test_maint_build(PG_FUNCTION_ARGS)
{
	const char *build = text_to_cstring(PG_GETARG_TEXT_PP(0));

	if (strlcpy(sift_dsm_test_build, build, sizeof(sift_dsm_test_build)) >= sizeof(sift_dsm_test_build))
		elog(ERROR, "the test build ID is too long");
	PG_RETURN_VOID();
}

Datum
sift_test_exhaust_main_shmem(PG_FUNCTION_ARGS)
{
	Size bytes = 0;

	for (Size chunk = 1 << 20; chunk != 0; chunk >>= 1)
		while (ShmemAllocNoError(chunk) != NULL)
			bytes += chunk;
	PG_RETURN_INT64(bytes);
}

PG_FUNCTION_INFO_V1(sift_test_maint_pg_worker);
extern PGDLLEXPORT void sift_test_maint_pg_worker_main(Datum main_arg);

void
sift_test_maint_pg_worker_main(Datum main_arg)
{
	pqsignal(SIGTERM, die);
	BackgroundWorkerUnblockSignals();
	if (MyBgworkerEntry->bgw_flags & BGWORKER_BACKEND_DATABASE_CONNECTION)
		BackgroundWorkerInitializeConnectionByOid(DatumGetObjectId(main_arg), InvalidOid, 0);
	for (;;)
	{
		ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
		(void) WaitLatch(MyLatch, WL_LATCH_SET | WL_EXIT_ON_PM_DEATH, -1, PG_WAIT_EXTENSION);
	}
}

Datum
sift_test_maint_pg_worker(PG_FUNCTION_ARGS)
{
	BackgroundWorker bw = {0};
	BackgroundWorkerHandle *handle;
	pid_t		pid;

	bw.bgw_flags = BGWORKER_SHMEM_ACCESS | (PG_GETARG_BOOL(0) ? BGWORKER_BACKEND_DATABASE_CONNECTION : 0);
	bw.bgw_start_time = BgWorkerStart_RecoveryFinished;
	bw.bgw_restart_time = BGW_NEVER_RESTART;
	bw.bgw_main_arg = ObjectIdGetDatum(MyDatabaseId);
	bw.bgw_notify_pid = MyProcPid;
	strlcpy(bw.bgw_library_name, "pg_sift", BGW_MAXLEN);
	strlcpy(bw.bgw_function_name, "sift_test_maint_pg_worker_main", BGW_MAXLEN);
	strlcpy(bw.bgw_name, "sift test slot holder", BGW_MAXLEN);
	strlcpy(bw.bgw_type, bw.bgw_name, BGW_MAXLEN);
	if (!RegisterDynamicBackgroundWorker(&bw, &handle) || WaitForBackgroundWorkerStartup(handle, &pid) != BGWH_STARTED)
		elog(ERROR, "the test could not start a PostgreSQL background worker");
	PG_RETURN_INT32(pid);
}

static const char *const enq_names[] = {
	[SIFT_ENQ_QUEUED] = "queued",
	[SIFT_ENQ_COALESCED] = "coalesced",
	[SIFT_ENQ_UPGRADED] = "upgraded",
	[SIFT_ENQ_EVICTED] = "evicted",
	[SIFT_ENQ_FULL] = "full",
	[SIFT_ENQ_UNAVAILABLE] = "unavailable"
};

const char *
sift_maint_enq_name(SiftMaintEnq res)
{
	return enq_names[res];
}

Datum
sift_test_maint_enqueue(PG_FUNCTION_ARGS)
{
	SiftMaintReq req = {.db = MyDatabaseId,.rel = PG_GETARG_OID(0),.kind = PG_GETARG_INT32(1),.tier = SIFT_MAINT_TIER_DEFAULT};

	if (req.kind < 0 || req.kind >= SIFT_MK_N)
		elog(ERROR, "invalid kind of maintenance");
	req.wake_backoff = req.kind == SIFT_MK_DERIVED_REFRESH;
	PG_RETURN_TEXT_P(cstring_to_text(sift_maint_enq_name(sift_maint_enqueue_here(&req))));
}

Datum
sift_test_maint_enqueue_part(PG_FUNCTION_ARGS)
{
	SiftMaintReq req = {.db = MyDatabaseId,.rel = PG_GETARG_OID(0),.kind = PG_GETARG_INT32(1),.tier = SIFT_MAINT_TIER_DEFAULT,.part_id = (uint64) PG_GETARG_INT64(2)};

	if (req.kind < 0 || req.kind >= SIFT_MK_N)
		elog(ERROR, "invalid kind of maintenance");
	if (sift_maint_part_parallel(req.kind, req.part_id))
		ereport(ERROR, errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("a request for one partition needs the key of the partition"),
				errhint("Use sift._test_f2_maint_enqueue_part."));
	PG_RETURN_TEXT_P(cstring_to_text(sift_maint_enq_name(sift_maint_enqueue_here(&req))));
}

Datum
sift_test_maint_queue_diag(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	uint64		fast = 0;
	Datum		v[3] = {0};
	bool		n[3] = {0};

	if (m != NULL)
	{
		sift_shm_lock(&m->lock);
		v[0] = Int64GetDatum((int64) m->stats.coalesced);
		sift_shm_unlock(&m->lock);
		for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
			fast += pg_atomic_read_u64(&m->coalesced[i].n);
		v[1] = Int64GetDatum((int64) fast);
		v[2] = Int64GetDatum((int64) pg_atomic_read_u32(&m->seq));
	}
	return sift_result_row(fcinfo, v, n);
}

Datum
sift_test_maint_stats(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	SiftMaintStatus st = {0};
	Datum		v[5];
	bool		n[5] = {0};

	if (m != NULL)
		(void) sift_maint_snapshot(m, &sift_maint_server_host, NULL, &st);
	v[0] = Int64GetDatum(st.stats.enqueued);
	v[1] = Int64GetDatum(st.stats.coalesced);
	v[2] = Int64GetDatum(st.stats.completed);
	v[3] = Int64GetDatum(st.stats.spawned);
	v[4] = Int32GetDatum(st.queued[0] + st.queued[1] + st.queued[2] + st.queued[3] + st.claimed);
	return sift_result_row(fcinfo, v, n);
}

Datum
sift_test_maint_rel_stats(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	Oid			rel = PG_GETARG_OID(0);
	const char *job = text_to_cstring(PG_GETARG_TEXT_PP(2));
	const SiftMaintKind kind = sift_maint_kind_of_name(job);
	SiftMaintTestWatch watch;
	Datum		v[2];
	bool		n[2] = {0};

	if (m == NULL)
		elog(ERROR, "the maintenance queue is unavailable");
	if (kind == SIFT_MK_N && strcmp(job, "any") != 0)
		elog(ERROR, "unknown maintenance job \"%s\"", job);
	sift_shm_lock(&m->lock);
	if (PG_GETARG_BOOL(1))
		m->test_watch = (SiftMaintTestWatch) {.db = MyDatabaseId, .rel = rel, .kind = kind};
	watch = m->test_watch;
	sift_shm_unlock(&m->lock);
	if (watch.db != MyDatabaseId || watch.rel != rel || watch.kind != kind)
		elog(ERROR, "the maintenance queue is not watching this index and job");
	v[0] = Int64GetDatum(watch.enqueued);
	v[1] = Int64GetDatum(watch.attempts);
	return sift_result_row(fcinfo, v, n);
}

void
sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id)
{
	uint32		k;

	w->attempts++;
	for (k = 0; k < w->nparts; k++)
		if (w->part_id[k] == part_id)
			break;
	if (k < SIFT_MAINT_TEST_PARTS)
	{
		if (k == w->nparts)
		{
			w->part_id[k] = part_id;
			w->nparts++;
		}
		w->part_attempts[k]++;
	}
}

Datum
sift_test_maint_part_attempts(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	Oid			rel = PG_GETARG_OID(0);
	const char *job = text_to_cstring(PG_GETARG_TEXT_PP(1));
	const SiftMaintKind kind = sift_maint_kind_of_name(job);
	SiftMaintTestWatch watch;
	StringInfoData buf;

	if (m == NULL)
		elog(ERROR, "the maintenance queue is unavailable");
	if (kind == SIFT_MK_N && strcmp(job, "any") != 0)
		elog(ERROR, "unknown maintenance job \"%s\"", job);
	sift_shm_lock(&m->lock);
	watch = m->test_watch;
	sift_shm_unlock(&m->lock);
	if (watch.db != MyDatabaseId || watch.rel != rel || watch.kind != kind)
		elog(ERROR, "the maintenance queue is not watching this index and job");
	initStringInfo(&buf);
	for (uint32 k = 0; k < watch.nparts; k++)
		appendStringInfo(&buf, "%s" UINT64_FORMAT "=" UINT64_FORMAT, k ? "," : "", watch.part_id[k], watch.part_attempts[k]);
	PG_RETURN_TEXT_P(cstring_to_text_with_len(buf.data, buf.len));
}

Datum
sift_test_maint_can_write(PG_FUNCTION_ARGS)
{
	const uint64 budget = (uint64) PG_GETARG_INT32(0) << 20;
	const uint64 bytes = (uint64) PG_GETARG_INT32(3) << 20;
	const bool	indivisible = PG_GETARG_BOOL(4);
	uint64		wal = pgWalUsage.wal_bytes;
	bool		allowed;

	(void) sift_maint_step_begin();
	pgWalUsage.wal_bytes += (uint64) PG_GETARG_INT32(1) << 10;
	sift_maint_written((uint64) PG_GETARG_INT32(2) << 20);
	allowed = sift_maint_step_can_write_est(budget, bytes, indivisible);
	if (allowed && PG_GETARG_BOOL(5))
		allowed = sift_maint_step_can_write_est(budget, bytes, indivisible);
	pgWalUsage.wal_bytes = wal;
	sift_maint_step_end();
	PG_RETURN_BOOL(allowed);
}

Datum
sift_test_maint_step_spent(PG_FUNCTION_ARGS)
{
	Oid			lock_rel = PG_GETARG_OID(3);
	bool		lock_wal = false;
	bool		spent;

	(void) sift_maint_step_begin();
	if (OidIsValid(lock_rel))
	{
		const uint64 wal_at = pgWalUsage.wal_bytes;

		LockRelationOid(lock_rel, AccessExclusiveLock);
		lock_wal = pgWalUsage.wal_bytes > wal_at;
	}
	sift_maint_written((uint64) PG_GETARG_INT32(1) << 10);
	sift_worker_queue_tier(PG_GETARG_INT32(0));
	spent = sift_maint_step_spent(PG_GETARG_INT32(2));
	sift_worker_queue_leave();
	sift_maint_step_end();
	if (OidIsValid(lock_rel) && !lock_wal)
		elog(ERROR, "test maintenance lock generated no WAL");
	PG_RETURN_BOOL(spent);
}

Datum
sift_test_maint_budgeted_step(PG_FUNCTION_ARGS)
{
	SiftMaintClaim claim = {.db = MyDatabaseId,.rel = PG_GETARG_OID(0),.kind = PG_GETARG_INT32(1),.tier = SIFT_TIER_P1};
	const uint64 seed = PG_GETARG_INT32(2);
	const uint64 wal_at = pgWalUsage.wal_bytes;
	Datum		v[4];
	bool		n[4] = {0};

	(void) sift_maint_step_begin();
	pgWalUsage.wal_bytes += seed;
	PG_TRY();
	{
		SiftMaintStep step;

		if (claim.kind == SIFT_MK_DERIVED_REFRESH)
			step = sift_derived_step(claim.rel);
		else
		{
			Relation	rel = sift_open_target(claim.rel, ShareUpdateExclusiveLock, ACL_MAINTAIN);

			step = sift_maint_relation_step(rel, &claim);
			relation_close(rel, NoLock);
		}
		v[0] = BoolGetDatum(step == SIFT_MSTEP_MORE);
		v[1] = Int64GetDatum(sift_maint_step_bytes());
		v[2] = Int64GetDatum(pgWalUsage.wal_bytes - wal_at - seed);
		v[3] = BoolGetDatum(step == SIFT_MSTEP_BUSY);
	}
	PG_FINALLY();
	{
		sift_maint_step_end();
		pgWalUsage.wal_bytes -= seed;
	}
	PG_END_TRY();
	return sift_result_row(fcinfo, v, n);
}

Datum
sift_test_worker_slots(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT32(sift_worker_test_hold(PG_GETARG_INT32(0)));
}

/* Holds n workers of the queue as running ones of this backend (0: gives them back): the number held */
Datum
sift_test_maint_workers_hold(PG_FUNCTION_ARGS)
{
	static SiftMaintTicket held[SIFT_MAINT_MAX_WORKERS];
	static int	nheld;
	SiftMaintShmem *m = sift_maint_table();
	int			n = PG_GETARG_INT32(0);

	if (m == NULL)
		elog(ERROR, "the table of the queue is not there");
	while (nheld > 0)
		sift_maint_worker_exit(m, held[--nheld].worker, MyProcPid);
	while (nheld < n && nheld < SIFT_MAINT_MAX_WORKERS && (held[nheld] = sift_maint_worker_reserve(m, &sift_maint_server_host, MyDatabaseId, SIFT_TIER_P0)).worker >= 0)
		(void) sift_maint_worker_started(m, held[nheld++], MyDatabaseId, MyProcPid, MyProcNumber);
	PG_RETURN_INT32(nheld);
}

Datum
sift_test_maint_workers(PG_FUNCTION_ARGS)
{
	Datum		v[2] = {Int32GetDatum(sift_worker_legacy_active()), Int32GetDatum(sift_maint_active_workers())};
	bool		n[2] = {0};

	return sift_result_row(fcinfo, v, n);
}

/* Asks the workers of this database for a rescan of it, as a request the full queue refused does */
Datum
sift_test_maint_rescan(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();

	if (m == NULL)
		elog(ERROR, "the table of the queue is not there");
	sift_maint_begin(m);
	sift_maint_db_mark_rescan(m, MyDatabaseId);
	sift_maint_end(m);
	PG_RETURN_VOID();
}

Datum
sift_test_maint_enqueue_ex(PG_FUNCTION_ARGS)
{
	SiftMaintReq req = {
		.db = MyDatabaseId,
		.rel = PG_GETARG_OID(0),
		.kind = PG_GETARG_INT32(1),
		.tier = PG_GETARG_INT32(2),
		.urgency = (uint32) Max(0, PG_GETARG_INT32(3)),
		.wake_backoff = PG_GETARG_BOOL(5),
		.part_id = PG_NARGS() > 6 ? (uint64) PG_GETARG_INT64(6) : 0
	};
	int32		delay_ms = PG_GETARG_INT32(4);

	if (req.kind < 0 || req.kind >= SIFT_MK_N)
		elog(ERROR, "invalid kind of maintenance");
	if (delay_ms > 0)
		req.not_before = GetCurrentTimestamp() + (TimestampTz) delay_ms * 1000;
	PG_RETURN_TEXT_P(cstring_to_text(sift_maint_enq_name(sift_maint_enqueue_here(&req))));
}

Datum
sift_test_maint_idle_diag(PG_FUNCTION_ARGS)
{
	SiftMaintShmem *m = sift_maint_table();
	bool		reset = PG_GETARG_BOOL(0);
	Datum		v[3] = {0};
	bool		n[3] = {0};

	if (m != NULL)
	{
		if (reset)
		{
			pg_atomic_write_u64(&m->test_watch.self_wakes, 0);
			pg_atomic_write_u64(&m->test_watch.peer_wakes, 0);
			pg_atomic_write_u64(&m->test_watch.idle_rounds, 0);
		}
		v[0] = Int64GetDatum((int64) pg_atomic_read_u64(&m->test_watch.self_wakes));
		v[1] = Int64GetDatum((int64) pg_atomic_read_u64(&m->test_watch.peer_wakes));
		v[2] = Int64GetDatum((int64) pg_atomic_read_u64(&m->test_watch.idle_rounds));
	}
	return sift_result_row(fcinfo, v, n);
}

#endif							/* SIFT_TESTING */
