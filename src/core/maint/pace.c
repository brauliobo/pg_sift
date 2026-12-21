/*
 * core/maint/pace.c - the pacing and the standby-safe horizon of the maintenance of format major 2 (core/maint/pace.h).
 */
#include "postgres.h"

#include "port/atomics.h"

#include "core/maint/pace.h"

/* A reader that loads a slot a writer stored also sees the odd version the writer set before it, on a weakly ordered CPU too, and discards its copy */
#define LOAD(p)			__atomic_load_n(&(p), __ATOMIC_ACQUIRE)
#define STORE(p, v)		__atomic_store_n(&(p), (v), __ATOMIC_RELEASE)

void
sift_horizon_ring_init(SiftStandbyHorizon *r)
{
	memset(r, 0, sizeof(*r));
}

bool
sift_horizon_ring_record(SiftStandbyHorizon *r, TimestampTz now, FullTransactionId raw)
{
	uint32		v = __atomic_load_n(&r->version, __ATOMIC_ACQUIRE);
	uint32		head;

	if ((v & 1) != 0 || !__atomic_compare_exchange_n(&r->version, &v, v + 1, false, __ATOMIC_ACQUIRE, __ATOMIC_RELAXED))
		return false;
	head = LOAD(r->head);
	if (head > 0 && now - LOAD(r->slot[(head - 1) % SIFT_HORIZON_RING_SLOTS].ts) < (TimestampTz) SIFT_HORIZON_SAMPLE_SECS * USECS_PER_SEC)
	{
		__atomic_store_n(&r->version, v, __ATOMIC_RELEASE);
		return false;
	}
	STORE(r->slot[head % SIFT_HORIZON_RING_SLOTS].ts, now);
	STORE(r->slot[head % SIFT_HORIZON_RING_SLOTS].horizon, U64FromFullTransactionId(raw));
	STORE(r->head, head + 1);
	__atomic_store_n(&r->version, v + 2, __ATOMIC_RELEASE);
	return true;
}

/* A copy of the ring as it was between two reads of an unchanged, even version; false when a writer did not leave it */
static bool
ring_copy(const SiftStandbyHorizon *r, SiftStandbyHorizon *out)
{
	for (int tries = 0; tries < 1000; tries++)
	{
		uint32		v = __atomic_load_n(&r->version, __ATOMIC_ACQUIRE);

		if ((v & 1) != 0)
			continue;
		out->head = LOAD(r->head);
		for (int i = 0; i < SIFT_HORIZON_RING_SLOTS; i++)
		{
			out->slot[i].ts = LOAD(r->slot[i].ts);
			out->slot[i].horizon = LOAD(r->slot[i].horizon);
		}
		if (__atomic_load_n(&r->version, __ATOMIC_RELAXED) == v)
			return true;
	}
	return false;
}

static FullTransactionId
sift_horizon_ring_lagged(const SiftStandbyHorizon *r, TimestampTz now, FullTransactionId raw)
{
	SiftStandbyHorizon c;
	const SiftHorizonSample *best = NULL,
			   *oldest = NULL;
	uint64		h;

	if (!ring_copy(r, &c))
		return raw;
	for (int i = 0; i < SIFT_HORIZON_RING_SLOTS; i++)
	{
		const SiftHorizonSample *s = &c.slot[i];

		if (s->ts == 0)
			continue;
		if (oldest == NULL || s->ts < oldest->ts)
			oldest = s;
		if (now - s->ts >= (TimestampTz) SIFT_STANDBY_SAFE_LAG_SECS * USECS_PER_SEC && (best == NULL || s->ts > best->ts))
			best = s;
	}
	if (best == NULL)
		best = oldest;
	if (best == NULL)
		return raw;
	h = best->horizon;
	return FullTransactionIdPrecedes(FullTransactionIdFromU64(h), raw) ? FullTransactionIdFromU64(h) : raw;
}

static bool
sift_horizon_wraparound_urgent(TransactionId next, TransactionId oldest, int freeze_max_age)
{
	return TransactionIdIsNormal(oldest) && (uint32) (next - oldest) > (uint32) freeze_max_age / 2;
}

static uint32
sift_f2_pace_units(uint64 *acc, uint64 npages)
{
	uint32		units;

	*acc += npages;
	units = (uint32) (*acc / SIFT_F2_PACE_UNIT_PAGES);
	*acc %= SIFT_F2_PACE_UNIT_PAGES;
	return units;
}

uint64
sift_f2_pace_deadline_us(uint64 now_us, uint64 wal_due_us, uint32 units, int delay_ms)
{
	uint64		page_due = delay_ms > 0 ? now_us + (uint64) units * (uint64) delay_ms * 1000 : now_us;

	return Max(Max(now_us, wal_due_us), page_due);
}

/* The shared deadline carries at most one batch of idle credit. */
static uint64
wal_reserve(pg_atomic_uint64 *bucket, uint64 now, uint64 bytes, int kbps)
{
	uint64		rate = (uint64) kbps * 1024;
	uint64		burst = (uint64) SIFT_F2_PACE_UNIT_PAGES * BLCKSZ * USECS_PER_SEC / rate;
	uint64		cost = (bytes * USECS_PER_SEC + rate - 1) / rate;
	uint64		next = pg_atomic_read_u64(bucket);
	uint64		due;

	do
	{
		due = Max(next, now - Min(burst, now)) + cost;
	} while (!pg_atomic_compare_exchange_u64(bucket, &next, due));
	return due;
}

#ifndef SIFT_S49_STANDALONE
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_class.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "postmaster/interrupt.h"
#include "storage/ipc.h"
#include "storage/procarray.h"
#include "executor/instrument.h"
#include "utils/guc.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "core/horizon.h"
#include "replication/walsender.h"
#include "core/maint/maint.h"
#include "core/maint/pacer.h"
#include "core/maint/sched.h"
#include "core/part_lock.h"
#include "core/wal_conflict.h"
#include "core/waits.h"
#include "core/worker.h"

static SiftStandbyHorizon local_ring;
static SiftStandbyHorizon *ring = &local_ring;

void
sift_standby_horizon_attach(SiftStandbyHorizon *shared)
{
	ring = shared != NULL ? shared : &local_ring;
}

static bool
table_near_wraparound(Relation rel)
{
	Oid			table = rel->rd_index != NULL ? rel->rd_index->indrelid : RelationGetRelid(rel);
	HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(table));
	bool		urgent;

	if (!HeapTupleIsValid(tup))
		return false;
	urgent = sift_horizon_wraparound_urgent(XidFromFullTransactionId(ReadNextFullTransactionId()), ((Form_pg_class) GETSTRUCT(tup))->relfrozenxid, autovacuum_freeze_max_age);
	ReleaseSysCache(tup);
	return urgent;
}

FullTransactionId
sift_standby_safe_horizon(Relation index, bool urgent_freeze)
{
	FullTransactionId raw;
	TimestampTz now;
	SiftMaintShmem *m = sift_maint_table();

	raw = sift_horizon(index);
	now = GetCurrentTimestamp();
	if (m == NULL || pg_atomic_read_u32(&m->launcher) == 0)
		return raw;
	(void) sift_horizon_ring_record(ring, now, raw);
	if (!XLogStandbyInfoActive() || !sift_standby_conflicts || urgent_freeze || !sift_maint_standby_streams() || table_near_wraparound(index))
		return raw;
	return sift_horizon_ring_lagged(ring, now, raw);
}

bool
sift_standby_horizon_streaming(void)
{
	return XLogStandbyInfoActive() && sift_standby_conflicts && sift_maint_standby_streams();
}

bool
sift_standby_horizon_watchable(void)
{
	return XLogStandbyInfoActive() && sift_standby_conflicts && max_wal_senders > 0;
}

void
sift_standby_horizon_heartbeat(void)
{
	if (ring == &local_ring)
		(void) sift_maint_table();
	if (!sift_standby_horizon_streaming())
		return;
	(void) sift_horizon_ring_record(ring, GetCurrentTimestamp(),
									FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(),
																	 GetOldestNonRemovableTransactionId(NULL)));
}

uint64
sift_f2_step_budget(void)
{
	return (sift_maint_sync_standby_lag(NULL) ? UINT64CONST(32) : UINT64CONST(64)) << 20;
}

static uint64 wal_base;
static bool wal_started;
static bool par_paced;
static bool fg_wal_only;
static bool par_wal_only;
static int	par_tier;
static int	explicit_wal_rate;
static Oid	explicit_bucket_rel;

static bool
pace_active(void)
{
	return sift_worker_paced() || AmAutoVacuumWorkerProcess() || par_paced || fg_wal_only;
}

static bool
pace_wal_only(void)
{
	return fg_wal_only || par_wal_only;
}

bool
sift_f2_pace_active(void)
{
	return pace_active();
}

bool
sift_f2_pace_capture(SiftParPace *out)
{
	memset(out, 0, sizeof(*out));
	if (!pace_active())
		return false;
	out->paced = true;
	if (pace_wal_only())
	{
		out->wal_only = true;
		out->tier = SIFT_TIER_P2;
		out->delay = -1;
		out->wal_rate = explicit_wal_rate;
		out->bucket_rel = explicit_bucket_rel;
		out->queue_rel = InvalidOid;
	}
	else
	{
		out->wal_only = false;
		out->tier = sift_worker_paced() ? sift_worker_tier() : (par_paced ? par_tier : SIFT_TIER_P2);
		sift_pacer_get_worker_state(&out->delay, &out->wal_rate, &out->bucket_rel, &out->queue_rel);
	}
	return true;
}

/* A helper that an error ends never detaches, and its leader counts only the WAL of the helpers that finish: the exit debits what it wrote */
static void
helper_exit(int code, Datum arg)
{
	if (par_paced)
		sift_f2_pace_reset();
}

void
sift_f2_pace_attach_parallel(const SiftParPace *p)
{
	static bool exit_debits;

	if (p == NULL || !p->paced)
		return;
	if (!exit_debits)
	{
		sift_shm_register_before_exit(helper_exit, (Datum) 0);
		exit_debits = true;
	}
	par_paced = true;
	par_wal_only = p->wal_only;
	par_tier = p->tier;
	if (p->wal_only)
	{
		explicit_wal_rate = p->wal_rate;
		explicit_bucket_rel = p->bucket_rel;
	}
	else
		sift_pacer_set_worker_state(p->delay, p->wal_rate, p->bucket_rel, p->queue_rel);
	sift_f2_pace_reset();
	sift_f2_pace_begin();
}

void
sift_f2_pace_detach_parallel(void)
{
	if (!par_paced)
		return;
	sift_f2_pace_pay();
	if (!par_wal_only)
	{
		sift_pacer_reset_options();
		sift_pacer_queue_relation(InvalidOid);
	}
	par_paced = false;
	par_wal_only = false;
	par_tier = SIFT_TIER_P2;
	explicit_wal_rate = 0;
	explicit_bucket_rel = InvalidOid;
	sift_f2_pace_reset();
}

void
sift_f2_pace_advance_wal(uint64 bytes)
{
	if (wal_started)
		wal_base += bytes;
}

bool
sift_f2_pace_fg_enter(int wal_rate_kbps, Oid bucket_rel)
{
	if (wal_rate_kbps <= 0 || pace_active())
		return false;
	fg_wal_only = true;
	explicit_wal_rate = wal_rate_kbps;
	explicit_bucket_rel = bucket_rel;
	sift_f2_pace_reset();
	sift_f2_pace_begin();
	return true;
}

void
sift_f2_pace_fg_leave(void)
{
	if (!fg_wal_only)
		return;
	sift_f2_pace_reset();
	fg_wal_only = false;
	explicit_wal_rate = 0;
	explicit_bucket_rel = InvalidOid;
}

static void
reload_pending(void)
{
	if (ConfigReloadPending && (MyBackendType == B_BG_WORKER || AmAutoVacuumWorkerProcess()))
	{
		ConfigReloadPending = false;
		ProcessConfigFile(PGC_SIGHUP);
		if (AmAutoVacuumWorkerProcess())
			VacuumUpdateCosts();
	}
}

static uint64 charged;
static uint32 owed;
static uint64 wal_due;

void
sift_f2_pace_begin(void)
{
	if (pace_active() && !wal_started)
	{
		wal_started = true;
		wal_base = pgWalUsage.wal_bytes;
	}
}

/* The WAL written since the last debit goes into the shared bucket at once, wherever the process stands: the deadline it sets is kept until a safe place to wait */
static void
wal_debit(uint64 now_us)
{
	SiftMaintShmem *m;
	uint64		bytes = pgWalUsage.wal_bytes >= wal_base ? pgWalUsage.wal_bytes - wal_base : 0;

	wal_base = pgWalUsage.wal_bytes;
	if (bytes > 0 && (m = sift_maint_table()) != NULL)
	{
		pg_atomic_uint64 *bucket = pace_wal_only() ?
			sift_pacer_rel_wal_bucket(m, explicit_bucket_rel) : sift_pacer_wal_bucket(m);
		int			kbps = pace_wal_only() ? explicit_wal_rate : sift_pacer_wal_rate_kbps();
		uint64		due = wal_reserve(bucket, now_us, bytes, kbps);

		wal_due = Max(wal_due, due);
	}
}

/* Every exit debits the WAL written since the last payment, even where nothing may wait for it */
void
sift_f2_pace_reset(void)
{
	instr_time	now;

	if (wal_started && pace_active())
	{
		INSTR_TIME_SET_CURRENT(now);
		wal_debit(INSTR_TIME_GET_MICROSEC(now));
	}
	charged = 0;
	owed = 0;
	wal_due = 0;
	wal_started = false;
	wal_base = 0;
}

static bool
pace_should_yield(void)
{
	/* A parallel leader cannot yield mid-batch on cap_yield; skipping WAL pacing would let it race unpaced ahead of its workers. */
	return sift_maint_step_lock_waiter() || (!IsInParallelMode() && sift_maint_step_cap_yield()) ||
		(!sift_maint_async_enabled() && (sift_worker_paced() || par_paced));
}

void
sift_f2_pace_pay(void)
{
	uint32		units;
	instr_time	now;
	uint64		now_us,
				due;
	int			delay_ms = 0;
	int64		wait;

	if (!pace_active())
		return;
	sift_f2_pace_begin();
	INSTR_TIME_SET_CURRENT(now);
	now_us = INSTR_TIME_GET_MICROSEC(now);
	wal_debit(now_us);
	if (sift_part_lock_held())
		return;
	reload_pending();
	units = owed;
	owed = 0;
	due = wal_due;
	wal_due = 0;
	if (pace_should_yield())
		return;
	if (units > 0 && !pace_wal_only())
	{
		SiftPacerTier tier = sift_worker_paced() ? (SiftPacerTier) sift_worker_tier() :
			(par_paced ? (SiftPacerTier) par_tier : SIFT_TIER_P2);

		delay_ms = sift_pacer_pause_ms(tier, InvalidOid);
#ifdef SIFT_TESTING
		if (delay_ms > 0)
			for (uint32 i = 0; i < units; i++)
				elog(LOG, "sift test: throttle nap");
#endif
	}
	due = sift_f2_pace_deadline_us(now_us, due, units, delay_ms);
	if ((wait = (int64) due - (int64) now_us) <= 0)
		return;
	sift_maint_waiting_pace(true);
	do
	{
		const int64 slice = sift_maint_step_active() ? 100 : 1000;

		sift_wait(SIFT_WAIT_MAINT_PACE, Min((wait + 999) / 1000, slice));
		reload_pending();
		if (pace_should_yield())
			break;
		INSTR_TIME_SET_CURRENT(now);
	} while ((wait = (int64) due - (int64) INSTR_TIME_GET_MICROSEC(now)) > 0);
	sift_maint_waiting_pace(false);
}

void
sift_f2_pace_pages(uint64 npages)
{
	if (!pace_active())
		return;
	owed += sift_f2_pace_units(&charged, npages);
	sift_f2_pace_pay();
}
#endif
