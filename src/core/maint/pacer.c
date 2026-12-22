/*
 * core/maint/pacer.c - see maint_pacer.h
 */
#include "postgres.h"

#ifdef __linux__
#include <sched.h>
#endif
#include <unistd.h>

#include "miscadmin.h"
#include "port/atomics.h"
#include "storage/bufmgr.h"
#include "storage/spin.h"
#include "utils/backend_status.h"
#include "utils/memutils.h"
#include "utils/timestamp.h"

#include "core/maint/options.h"
#include "core/derived.h"
#include "core/test_phase.h"
#include "core/shm/dsmreg.h"
#include "core/maint/pacer.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/sift.h"
#include "core/waits.h"
#include "core/worker.h"
#include "core/cachebudget.h"

#define TELEMETRY_NAME		"sift_pacer_2"
#define SAMPLE_US			(20 * INT64CONST(1000))
#define LOCK_YIELD_US		(2 * USECS_PER_SEC)
#define LOCK_YIELD_SLOTS	64
#define PACER_DB_SLOTS		64
#define WAL_REL_SLOTS		64
#define WAL_REL_WINDOW_US	(10 * USECS_PER_SEC)
#define LAT_FLOOR_US		1000						/* the slow average is never taken below 1 ms: a faster scan is not a spike */
#define DEFER_CAP_US		(120 * USECS_PER_SEC)		/* a throttled spell lets one cold step start per this long */
#define DEFER_LOG_AFTER_US	(60 * USECS_PER_SEC)		/* the deferral is said at LOG after this long without a quiet moment, once per DEFER_LOG_EVERY_US */
#define DEFER_LOG_EVERY_US	(10 * USECS_PER_MINUTE)
#define FOREGROUND_EVERY	64
#define FG_RECORD_EVERY_US	(50 * INT64CONST(1000))	/* a backend feeds the averages at most this often */
#define FG_IDLE_US			USECS_PER_SEC				/* a foreground that reported nothing for this long has ended: its averages fall back to the usual */
#define FG_QUIET_US			(100 * INT64CONST(1000))	/* the same when no backend is running: nobody is left for the spike to protect */

/* The foreground backends write their line, the workers theirs: a scan that reports its duration does not take the line of the decision away from the worker that reads it */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftPacerForeground
{
	pg_atomic_uint64 fg_lat_ewma_us;	/* fast average (1/16) of the duration of a scan of the foreground */
	pg_atomic_uint64 fg_lat_base_us;	/* slow average (1/256) of the same, never below LAT_FLOOR_US */
	pg_atomic_uint64 last_fg_ts;		/* the last operation of the foreground that fed the averages */
} SiftPacerForeground;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftPacerWorker
{
	pg_atomic_uint64 last_sample_ts;	/* the last look at the backends */
	pg_atomic_uint64 defer_until;		/* the next cold pass of this heavy spell: one P2 or P3 step starts at it */
	pg_atomic_uint64 deferred_since;	/* the start of this heavy spell, 0 when there is none */
	pg_atomic_uint64 defer_logged_at;
	pg_atomic_uint64 starved_at[SIFT_TIERS];	/* the last request of each tier that found no free worker */
	pg_atomic_uint32 active_oltp;
	pg_atomic_uint32 pacer_mode;
	pg_atomic_uint32 share_pm;
	pg_atomic_uint32 eff_delay_ms;		/* the delay of a P1 step now */
} SiftPacerWorker;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftPacerLockYield
{
	slock_t		lock;
	Oid			db;
	Oid			rel;
	TimestampTz at;
} SiftPacerLockYield;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftPacerDbSlot
{
	pg_atomic_uint32 db;		/* database Oid, InvalidOid when unused */
	SiftPacerForeground fg;
	SiftPacerWorker w;
} SiftPacerDbSlot;

typedef struct SiftPacerRelWrite
{
	slock_t		lock;
	Oid			db;
	Oid			rel;
	uint64		bytes;
	pg_atomic_uint64 next;
	TimestampTz window_start;
} SiftPacerRelWrite;

typedef struct SiftPacerTelemetry
{
	SiftPacerForeground fg;
	SiftPacerWorker w;
	SiftPacerDbSlot dbs[PACER_DB_SLOTS];
	SiftPacerLockYield yield[LOCK_YIELD_SLOTS];
	SiftPacerRelWrite rel_wal[WAL_REL_SLOTS];
} SiftPacerTelemetry;

BufferAccessStrategy sift_maint_ring;
uint32		sift_pacer_fg_ops = 15;
static Oid	queue_rel;

static void
slot_counters_init(SiftPacerForeground *fg, SiftPacerWorker *w)
{
	pg_atomic_init_u64(&fg->fg_lat_ewma_us, 0);
	pg_atomic_init_u64(&fg->fg_lat_base_us, 0);
	pg_atomic_init_u64(&fg->last_fg_ts, 0);
	pg_atomic_init_u64(&w->last_sample_ts, 0);
	pg_atomic_init_u64(&w->defer_until, 0);
	pg_atomic_init_u64(&w->deferred_since, 0);
	pg_atomic_init_u64(&w->defer_logged_at, 0);
	for (int i = 0; i < SIFT_TIERS; i++)
		pg_atomic_init_u64(&w->starved_at[i], 0);
	pg_atomic_init_u32(&w->active_oltp, 0);
	pg_atomic_init_u32(&w->pacer_mode, SIFT_PACE_FULL);
	pg_atomic_init_u32(&w->share_pm, 0);
	pg_atomic_init_u32(&w->eff_delay_ms, 0);
}

static void
telemetry_counters_init(SiftPacerTelemetry *t)
{
	slot_counters_init(&t->fg, &t->w);
	for (int i = 0; i < PACER_DB_SLOTS; i++)
	{
		pg_atomic_init_u32(&t->dbs[i].db, InvalidOid);
		slot_counters_init(&t->dbs[i].fg, &t->dbs[i].w);
	}
}

static void
telemetry_init(SIFT_DSM_INIT_ARGS)
{
	SiftPacerTelemetry *t = (SiftPacerTelemetry *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);

	telemetry_counters_init(t);
	for (int i = 0; i < LOCK_YIELD_SLOTS; i++)
	{
		SpinLockInit(&t->yield[i].lock);
		t->yield[i].db = t->yield[i].rel = InvalidOid;
		t->yield[i].at = 0;
	}
	for (int i = 0; i < WAL_REL_SLOTS; i++)
	{
		SpinLockInit(&t->rel_wal[i].lock);
		pg_atomic_init_u64(&t->rel_wal[i].next, 0);
		t->rel_wal[i].db = t->rel_wal[i].rel = InvalidOid;
		t->rel_wal[i].bytes = 0;
		t->rel_wal[i].window_start = 0;
	}
}

static SiftPacerTelemetry *
telemetry(void)
{
	static SiftPacerTelemetry own;
	static SiftPacerTelemetry *t;

	/* MEM[MEM-SHM-11]: DSM pacer telemetry sift_pacer_2 (fixed) */
	void	   *raw;

	if (t == NULL && (raw = sift_dsm_try(TELEMETRY_NAME, sizeof(own) + PG_CACHE_LINE_SIZE, telemetry_init)) != NULL)
		t = (SiftPacerTelemetry *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
	if (t == NULL)
	{
		SIFT_DSM_INIT_CALL(telemetry_init, &own);
		t = &own;
	}
	return t;
}

static int
share_pm_of(double share)
{
	return (int) (Min(Max(share, 0.0), 1.0) * 1000 + 0.5);
}

SiftPaceDecision
sift_pacer_decide(const SiftPaceLoad *l)
{
	double		heavy = (double) l->active_oltp / Max(l->cpu_slots, 2);
	double		busy = l->active_oltp < 2 ? 0.0 : heavy;
	double		spike = (double) l->lat_ewma_us / Max(l->lat_base_us, LAT_FLOOR_US);

	if (heavy >= 0.75 || spike >= 2.5 || l->lock_yields > 0)
		return (SiftPaceDecision) {SIFT_PACE_THROTTLED, share_pm_of(Max((heavy - 0.75) / 0.75, (spike - 2.5) / 2.5))};
	if (busy >= 0.25 || spike >= 1.5)
		return (SiftPaceDecision) {SIFT_PACE_MODERATE, share_pm_of(Max((busy - 0.25) / 0.5, spike - 1.5))};
	return (SiftPaceDecision) {SIFT_PACE_FULL, 0};
}

static int
lerp(int lo, int hi, int share_pm)
{
	return lo + (hi - lo) * share_pm / 1000;
}

int
sift_pacer_delay_ms(const SiftPaceDecision *d, SiftPacerTier tier, int base_delay_ms)
{
	switch (d->mode)
	{
		case SIFT_PACE_FULL:
			return tier == SIFT_TIER_P0 ? 0 : base_delay_ms;
		case SIFT_PACE_MODERATE:
			return tier == SIFT_TIER_P0 ? 0 : Max(base_delay_ms, tier == SIFT_TIER_P1 ? lerp(2, 15, d->share_pm) : lerp(10, 30, d->share_pm));
		case SIFT_PACE_THROTTLED:
		case SIFT_PACE_DEFERRED:
			return tier == SIFT_TIER_P0 ? lerp(0, 2, d->share_pm) : tier == SIFT_TIER_P1 ? Max(base_delay_ms, lerp(20, 50, d->share_pm)) : -1;
	}
	return 0;
}

int
sift_backends_visit(SiftBackendVisit visit, void *arg)
{
	int			n = 0;

	if (MyBEEntry == NULL)
		return 0;
	/* pgstat_beinit indexes the shared status array by MyProcNumber. */
	for (int i = 0; i < MaxBackends; i++)
	{
		const PgBackendStatus *s = &MyBEEntry[i - MyProcNumber];
		SiftBackendActivity activity;
		int before, after;

		do
		{
			pgstat_begin_read_activity(s, before);
			activity = (SiftBackendActivity) {s->st_backendType, s->st_state, s->st_databaseid, s->st_procpid, s->st_activity_start_timestamp};
			pgstat_end_read_activity(s, after);
			CHECK_FOR_INTERRUPTS();
		} while (!pgstat_read_activity_complete(before, after));
		if (activity.pid > 0)
			n += visit(&activity, arg);
	}
	return n;
}

static bool
running_in(const SiftBackendActivity *s, void *arg)
{
	Oid			db = *(const Oid *) arg;

	return s->type == B_BACKEND && (!OidIsValid(db) || s->db == db) && s->state == STATE_RUNNING;
}

typedef struct RecentOltpArg
{
	Oid			db;
	TimestampTz since;
} RecentOltpArg;

static bool
recent_oltp_in(const SiftBackendActivity *s, void *arg)
{
	const RecentOltpArg *a = arg;

	return s->type == B_BACKEND && (!OidIsValid(a->db) || s->db == a->db) &&
		(s->state == STATE_RUNNING || (s->activity_at != 0 && s->activity_at >= a->since));
}

int
sift_pacer_running_backends(Oid db)
{
	return sift_backends_visit(running_in, &db);
}

static int
cpu_slots(void)
{
#ifdef __linux__
	cpu_set_t	allowed;

	if (sched_getaffinity(0, sizeof(allowed), &allowed) == 0)
		return CPU_COUNT(&allowed);
#endif
	return Max((int) sysconf(_SC_NPROCESSORS_ONLN), 1);
}

static uint64
slot_activity(SiftPacerDbSlot *s)
{
	uint64		fg_ts = pg_atomic_read_u64(&s->fg.last_fg_ts);
	uint64		ts = pg_atomic_read_u64(&s->w.last_sample_ts);

	if (fg_ts > ts)
		ts = fg_ts;
	for (int i = 0; i < SIFT_TIERS; i++)
	{
		uint64		st = pg_atomic_read_u64(&s->w.starved_at[i]);

		if (st > ts)
			ts = st;
	}
	return ts;
}

static SiftPacerDbSlot *
db_slot(SiftPacerTelemetry *t, Oid db, bool create)
{
	uint32		start = sift_fmix32(db) % PACER_DB_SLOTS;
	SiftPacerDbSlot *empty = NULL;
	SiftPacerDbSlot *victim = NULL;
	uint32		victim_db = InvalidOid;
	uint64		victim_ts = PG_UINT64_MAX;

	/* sift_pacer_forget_db clears slots to InvalidOid without tombstones, so scan the full ring. */
	for (uint32 k = 0; k < PACER_DB_SLOTS; k++)
	{
		SiftPacerDbSlot *s = &t->dbs[(start + k) % PACER_DB_SLOTS];
		uint32		cur = pg_atomic_read_u32(&s->db);

		if (cur == db)
			return s;
		if (empty == NULL && cur == InvalidOid)
			empty = s;
		else if (create && cur != InvalidOid)
		{
			uint64		ts = slot_activity(s);

			if (victim == NULL || ts < victim_ts)
			{
				victim = s;
				victim_db = cur;
				victim_ts = ts;
			}
		}
	}
	if (!create)
		return NULL;
	if (empty != NULL)
	{
		uint32		expected = InvalidOid;

		if (pg_atomic_compare_exchange_u32(&empty->db, &expected, db) || expected == db)
			return empty;
	}
	for (uint32 k = 0; k < PACER_DB_SLOTS; k++)
	{
		SiftPacerDbSlot *s = &t->dbs[(start + k) % PACER_DB_SLOTS];
		uint32		cur = pg_atomic_read_u32(&s->db);

		if (cur == db)
			return s;
		if (cur == InvalidOid && (pg_atomic_compare_exchange_u32(&s->db, &cur, db) || cur == db))
			return s;
	}
	/* All slots are occupied: reclaim the least recently active slot so per-DB starvation tracking stays live. */
	if (victim != NULL && pg_atomic_compare_exchange_u32(&victim->db, &victim_db, db))
	{
		slot_counters_init(&victim->fg, &victim->w);
		pg_write_barrier();
		return victim;
	}
	return NULL;
}

void
sift_pacer_forget_db(Oid db)
{
	SiftPacerDbSlot *s = db_slot(telemetry(), db, false);

	if (s == NULL)
		return;
	memset(&s->fg, 0, sizeof(s->fg));
	memset(&s->w, 0, sizeof(s->w));
	pg_write_barrier();
	pg_atomic_write_u32(&s->db, InvalidOid);
}

static bool
slot_ptrs(SiftPacerTelemetry *t, Oid db, bool create, SiftPacerForeground **fg, SiftPacerWorker **w)
{
	SiftPacerDbSlot *s;

	*fg = &t->fg;
	*w = &t->w;
	if (!OidIsValid(db))
		return true;
	s = db_slot(t, db, create);
	if (s == NULL)
		return create;
	*fg = &s->fg;
	*w = &s->w;
	return true;
}

static SiftPaceDecision
current_for_db(SiftPacerTelemetry *t, Oid db, bool observer)
{
	SiftPacerForeground *fg;
	SiftPacerWorker *w;
	TimestampTz now = GetCurrentTimestamp();
	uint64		last;

	(void) slot_ptrs(t, db, true, &fg, &w);
	last = pg_atomic_read_u64(&w->last_sample_ts);
	if (MyBEEntry != NULL && now - (TimestampTz) last >= SAMPLE_US && pg_atomic_compare_exchange_u64(&w->last_sample_ts, &last, now))
	{
		RecentOltpArg arg = {.db = db,.since = now - SAMPLE_US};
		uint32		running = (uint32) sift_backends_visit(recent_oltp_in, &arg);
		uint32		raw = running - (observer && running > 0);
		uint32		prev = pg_atomic_read_u32(&w->active_oltp);
		uint32		active = raw >= prev ? raw : (prev + raw) / 2;
		int			cpus = cpu_slots();
		SiftPaceLoad load;
		SiftPaceDecision d;

		if (now - (TimestampTz) pg_atomic_read_u64(&fg->last_fg_ts) >= (active == 0 ? FG_QUIET_US : FG_IDLE_US))
			pg_atomic_write_u64(&fg->fg_lat_ewma_us, pg_atomic_read_u64(&fg->fg_lat_base_us));
		load = (SiftPaceLoad) {
			.active_oltp = active,
			.cpu_slots = Max(2, cpus - 1),
			.lat_ewma_us = pg_atomic_read_u64(&fg->fg_lat_ewma_us),
			.lat_base_us = pg_atomic_read_u64(&fg->fg_lat_base_us)
		};
		d = sift_pacer_decide(&load);
		if (d.mode == SIFT_PACE_THROTTLED && now < (TimestampTz) pg_atomic_read_u64(&w->defer_until))
			d.mode = SIFT_PACE_DEFERRED;
		if (d.mode < SIFT_PACE_THROTTLED)
		{
			pg_atomic_write_u64(&w->deferred_since, 0);
			pg_atomic_write_u64(&w->defer_until, 0);
		}
		pg_atomic_write_u32(&w->active_oltp, load.active_oltp);
		pg_atomic_write_u32(&w->share_pm, d.share_pm);
		pg_atomic_write_u32(&w->pacer_mode, d.mode);
		pg_atomic_write_u32(&w->eff_delay_ms, Max(0, sift_pacer_delay_ms(&d, SIFT_TIER_P1, sift_maintenance_cost_delay)));
	}
	return (SiftPaceDecision) {pg_atomic_read_u32(&w->pacer_mode), (int) pg_atomic_read_u32(&w->share_pm)};
}

static void
sift_pacer_snapshot_db(Oid db, SiftPacerSnapshot *out)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;
	uint64		last;

	if (!slot_ptrs(t, db, false, &fg, &w))
	{
		*out = (SiftPacerSnapshot) {0, SIFT_PACE_FULL, 0};
		return;
	}
	last = pg_atomic_read_u64(&w->last_sample_ts);
	if (last != 0 && GetCurrentTimestamp() - (TimestampTz) last >= 2 * SAMPLE_US)
		(void) current_for_db(t, db, MyBackendType == B_BACKEND);
	out->active_oltp = pg_atomic_read_u32(&w->active_oltp);
	out->mode = (SiftPacerMode) pg_atomic_read_u32(&w->pacer_mode);
	out->delay_ms = (int) pg_atomic_read_u32(&w->eff_delay_ms);
}

void
sift_pacer_snapshot(SiftPacerSnapshot *out)
{
	sift_pacer_snapshot_db(MyDatabaseId, out);
}

static TimestampTz fg_recorded_at;
static Oid	fg_recorded_db;
static uint32 fg_scans;

/* An operation of the foreground that took usecs ended at now: a backend feeds the averages at most once per FG_RECORD_EVERY_US */
static void
feed_foreground(Oid db, int64 usecs, TimestampTz now)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;
	uint64		ewma,
				base;

	if (db == fg_recorded_db && now - fg_recorded_at < FG_RECORD_EVERY_US)
		return;
	fg_recorded_at = now;
	fg_recorded_db = db;
	(void) slot_ptrs(t, db, true, &fg, &w);
	ewma = pg_atomic_read_u64(&fg->fg_lat_ewma_us);
	base = pg_atomic_read_u64(&fg->fg_lat_base_us);

	pg_atomic_write_u64(&fg->fg_lat_ewma_us, ewma == 0 ? (uint64) usecs : (ewma * 15 + usecs) >> 4);
	pg_atomic_write_u64(&fg->fg_lat_base_us, base == 0 ? Max((uint64) usecs, LAT_FLOOR_US) : Max((base * 255 + Min((uint64) usecs, base * 2)) >> 8, LAT_FLOOR_US));
	pg_atomic_write_u64(&fg->last_fg_ts, now);
}

void
sift_pacer_record_foreground(int64 usecs)
{
	feed_foreground(MyDatabaseId, usecs, GetCurrentTimestamp());
}

void
sift_pacer_note_foreground(int64 usecs)
{
	if (++fg_scans % FOREGROUND_EVERY == 0)
		sift_pacer_record_foreground(usecs);
}

static SiftPacerLockYield *
yield_entry(SiftPacerTelemetry *t, Oid db, Oid rel)
{
	uint64		key = ((uint64) db << 32) | rel;

	return &t->yield[sift_fmix64(key) % LOCK_YIELD_SLOTS];
}

void
sift_pacer_note_lock_yield(Oid rel)
{
	SiftPacerLockYield *y = yield_entry(telemetry(), MyDatabaseId, rel);
	TimestampTz now = GetCurrentTimestamp();

	SpinLockAcquire(&y->lock);
	y->db = MyDatabaseId;
	y->rel = rel;
	y->at = now;
	SpinLockRelease(&y->lock);
}

static bool
relation_yielded(SiftPacerTelemetry *t, Oid db, Oid rel, TimestampTz now)
{
	SiftPacerLockYield *y;
	bool		recent;

	if (!OidIsValid(rel))
		return false;
	y = yield_entry(t, db, rel);
	SpinLockAcquire(&y->lock);
	recent = y->db == db && y->rel == rel && now - y->at < LOCK_YIELD_US;
	SpinLockRelease(&y->lock);
	return recent && sift_pacer_running_backends(db) > 0;
}

void
sift_pacer_queue_relation(Oid rel)
{
	queue_rel = rel;
}

static SiftPacerRelWrite *
rel_write_slot(SiftPacerTelemetry *t, Oid rel)
{
	return &t->rel_wal[sift_fmix64(((uint64) MyDatabaseId << 32) | rel) % WAL_REL_SLOTS];
}

void
sift_pacer_note_rel_write(Oid rel, uint64 bytes)
{
	SiftPacerTelemetry *t;
	SiftPacerRelWrite *rw;
	TimestampTz now;

	if (!OidIsValid(rel) || bytes == 0)
		return;
	t = telemetry();
	rw = rel_write_slot(t, rel);
	now = GetCurrentTimestamp();
	SpinLockAcquire(&rw->lock);
	if (rw->db != MyDatabaseId || rw->rel != rel || now - rw->window_start >= WAL_REL_WINDOW_US)
	{
		rw->db = MyDatabaseId;
		rw->rel = rel;
		rw->bytes = bytes;
		rw->window_start = now;
	}
	else
		rw->bytes += bytes;
	SpinLockRelease(&rw->lock);
}


static int
rel_wal_boost_pct(SiftPacerTelemetry *t, Oid rel)
{
	SiftPacerRelWrite *rw;
	TimestampTz now;
	uint64		bytes = 0;
	int64		elapsed_us = 0;
	uint64		rate_kbps;

	if (!OidIsValid(rel))
		return 100;
	rw = rel_write_slot(t, rel);
	now = GetCurrentTimestamp();
	SpinLockAcquire(&rw->lock);
	if (rw->db == MyDatabaseId && rw->rel == rel && now - rw->window_start < WAL_REL_WINDOW_US)
	{
		bytes = rw->bytes;
		elapsed_us = Max(now - rw->window_start, INT64CONST(100000));
	}
	SpinLockRelease(&rw->lock);
	if (bytes == 0)
		return 100;
	rate_kbps = (bytes * 1000) / ((uint64) elapsed_us);
	if (rate_kbps >= 8192)
		return 200;
	if (rate_kbps >= 2048)
		return 150;
	return 100;
}

void
sift_pacer_note_starved(SiftPacerTier tier, Oid db, TimestampTz now)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;

	pg_atomic_write_u64(&t->w.starved_at[tier], now);
	(void) slot_ptrs(t, db, true, &fg, &w);
	pg_atomic_write_u64(&w->starved_at[tier], now);
}

static void
clear_starved_slot(SiftPacerWorker *w, SiftPacerTier tier, TimestampTz now)
{
	uint64		old = pg_atomic_read_u64(&w->starved_at[tier]);

	if (old != 0 && (TimestampTz) old <= now)
		(void) pg_atomic_compare_exchange_u64(&w->starved_at[tier], &old, 0);
}

void
sift_pacer_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;

	clear_starved_slot(&t->w, tier, now);
	if (OidIsValid(db) && slot_ptrs(t, db, false, &fg, &w))
		clear_starved_slot(w, tier, now);
}

bool
sift_pacer_should_yield(SiftPacerTier tier, Oid db, TimestampTz now)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;
	int64		window = (int64) Max(sift_maintenance_naptime, 1000) * 1000;

	if (!slot_ptrs(t, db, false, &fg, &w))
		return false;
	for (int higher = SIFT_TIER_P0; higher < (int) tier; higher++)
		if (now - (TimestampTz) pg_atomic_read_u64(&w->starved_at[higher]) < window)
			return true;
	return false;
}

static void
say_deferral(SiftPacerWorker *w, TimestampTz now)
{
	uint64		since = pg_atomic_read_u64(&w->deferred_since);
	uint64		logged = pg_atomic_read_u64(&w->defer_logged_at);
	bool		long_enough = since != 0 && now - (TimestampTz) since >= DEFER_LOG_AFTER_US &&
		now - (TimestampTz) logged >= DEFER_LOG_EVERY_US && pg_atomic_compare_exchange_u64(&w->defer_logged_at, &logged, now);

	ereport(long_enough ? LOG : DEBUG1,
			(errmsg("sift maintenance pacer defers background space and structural work (%u client backends running, a step of the worker sleeps %u ms)",
					pg_atomic_read_u32(&w->active_oltp), pg_atomic_read_u32(&w->eff_delay_ms))));
}

/* The launcher has no MyBEEntry to sample PgBackendStatus itself, but active workers refresh the shared per-DB pacer state every SAMPLE_US. */
static bool
pacer_cached_throttled(SiftPacerTelemetry *t, Oid db, TimestampTz now)
{
	SiftPacerForeground *fg;
	SiftPacerWorker *w;
	uint64		last;

	if (!slot_ptrs(t, db, false, &fg, &w))
		return false;
	last = pg_atomic_read_u64(&w->last_sample_ts);
	return last != 0 && now - (TimestampTz) last < FG_IDLE_US &&
		pg_atomic_read_u32(&w->pacer_mode) >= SIFT_PACE_THROTTLED;
}

typedef enum ColdTurn
{
	COLD_GO,					/* not throttled: cold work starts freely */
	COLD_PASS,					/* throttled, and the pass of the spell is due: the one that takes it starts */
	COLD_WAIT					/* throttled before the pass, or the relation yielded a lock */
} ColdTurn;

/* Where cold work of db stands at now, without taking anything: the first look under a throttled load starts the spell, its pass falls DEFER_CAP_US later */
static ColdTurn
cold_turn(SiftPacerTelemetry *t, Oid db, Oid rel, TimestampTz now, SiftPacerWorker **w, uint64 *pass)
{
	SiftPacerForeground *fg;
	uint64		since = 0;
	bool		throttled = MyBEEntry != NULL ? current_for_db(t, db, false).mode >= SIFT_PACE_THROTTLED : pacer_cached_throttled(t, db, now);

	(void) slot_ptrs(t, db, true, &fg, w);
	if (relation_yielded(t, db, rel, now))
		return COLD_WAIT;
	if (!throttled)
		return COLD_GO;
	if (pg_atomic_compare_exchange_u64(&(*w)->deferred_since, &since, now))
		pg_atomic_write_u64(&(*w)->defer_until, now + DEFER_CAP_US);
	*pass = pg_atomic_read_u64(&(*w)->defer_until);
	return *pass != 0 && now >= (TimestampTz) *pass ? COLD_PASS : COLD_WAIT;
}

bool
sift_pacer_cold_ready(Oid db, SiftPacerTier tier, Oid rel)
{
	SiftPacerWorker *w;
	uint64		pass;

	return tier < SIFT_TIER_P2 || !OidIsValid(db) || cold_turn(telemetry(), db, rel, GetCurrentTimestamp(), &w, &pass) != COLD_WAIT;
}

#ifdef SIFT_TESTING
static void (*pacer_before_cold_cas)(const volatile void *slot);
#endif

bool
sift_pacer_defer_db(Oid db, SiftPacerTier tier, Oid rel)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerWorker *w;
	uint64		pass;
	TimestampTz now = GetCurrentTimestamp();

	if (tier < SIFT_TIER_P2 || !OidIsValid(db))
		return false;
	switch (cold_turn(t, db, rel, now, &w, &pass))
	{
		case COLD_GO:
			return false;
		case COLD_PASS:
#ifdef SIFT_TESTING
			if (pacer_before_cold_cas != NULL)
				pacer_before_cold_cas(&w->defer_until);
#endif
			if (pg_atomic_compare_exchange_u64(&w->defer_until, &pass, now + DEFER_CAP_US))
				return false;
			break;
		case COLD_WAIT:
			break;
	}
	pg_atomic_write_u32(&w->pacer_mode, SIFT_PACE_DEFERRED);
	say_deferral(w, now);
	return true;
}

bool
sift_pacer_defer(SiftPacerTier tier, Oid rel)
{
	return sift_pacer_defer_db(MyDatabaseId, tier, rel);
}

bool
sift_pacer_throttled(Oid db)
{
	SiftPacerTelemetry *t = telemetry();

	if (!OidIsValid(db))
		return false;
	if (MyBEEntry == NULL)
		return pacer_cached_throttled(t, db, GetCurrentTimestamp());
	return current_for_db(t, db, false).mode >= SIFT_PACE_THROTTLED;
}

static int worker_delay = -1;
static int worker_rate = -1;
static Oid worker_bucket_rel;
static pg_atomic_uint64 *worker_bucket;

pg_atomic_uint64 *
sift_pacer_wal_bucket(SiftMaintShmem *m)
{
	return worker_bucket ? worker_bucket : &m->wal_next;
}

pg_atomic_uint64 *
sift_pacer_rel_wal_bucket(SiftMaintShmem *m, Oid rel)
{
	return OidIsValid(rel) ? &rel_write_slot(telemetry(), rel)->next : &m->wal_next;
}

void
sift_pacer_get_worker_state(int *delay, int *rate, Oid *bucket_rel, Oid *qrel)
{
	*delay = worker_delay;
	*rate = worker_rate;
	*bucket_rel = worker_bucket_rel;
	*qrel = queue_rel;
}

void
sift_pacer_set_worker_state(int delay, int rate, Oid bucket_rel, Oid qrel)
{
	worker_delay = delay;
	worker_rate = rate;
	worker_bucket_rel = OidIsValid(bucket_rel) ? bucket_rel : InvalidOid;
	worker_bucket = OidIsValid(worker_bucket_rel) ? &rel_write_slot(telemetry(), worker_bucket_rel)->next : NULL;
	queue_rel = qrel;
}

bool
sift_maint_worker_options(Relation rel)
{
	const SiftMaintOptions *opts = sift_maint_options(rel);

	worker_delay = opts->delay;
	worker_rate = opts->wal_rate;
	worker_bucket_rel = worker_rate < 0 ? InvalidOid : RelationGetRelid(rel);
	worker_bucket = OidIsValid(worker_bucket_rel) ? &rel_write_slot(telemetry(), worker_bucket_rel)->next : NULL;
#ifdef SIFT_TESTING
	if (sift_test_phase_gate && opts->enabled && sift_am_oid_is_derived(rel->rd_rel->relam))
	{
		elog(LOG, "sift test: derived delay=%d wal=%d memory=%d", worker_delay, sift_pacer_wal_rate_kbps(), sift_mem_maint_kb());
		sift_test_phase_wait(SIFT_TEST_PHASE_DERIVED_WORKER);
	}
#endif
	return opts->enabled;
}

void
sift_pacer_reset_options(void)
{
	worker_delay = worker_rate = -1;
	worker_bucket_rel = InvalidOid;
	worker_bucket = NULL;
}

int
sift_pacer_pause_ms(SiftPacerTier tier, Oid rel)
{
	const int	delay = worker_delay < 0 ? sift_maintenance_cost_delay : worker_delay;
	SiftPacerTelemetry *t = telemetry();
	SiftPaceDecision d = current_for_db(t, MyDatabaseId, false);
	int			ms;

	if (d.mode < SIFT_PACE_THROTTLED && relation_yielded(t, MyDatabaseId, OidIsValid(rel) ? rel : queue_rel, GetCurrentTimestamp()))
		d = (SiftPaceDecision) {SIFT_PACE_THROTTLED, 0};
	ms = sift_pacer_delay_ms(&d, tier, delay);

	if (ms < 0)
		ms = sift_pacer_delay_ms(&d, SIFT_TIER_P1, delay);
	return Max(ms, 0);
}

void
sift_maint_ring_open(void)
{
	static BufferAccessStrategy cached_ring;
	MemoryContext old;

	if (sift_maint_ring != NULL)
		return;
	if (cached_ring != NULL)
	{
		sift_maint_ring = cached_ring;
		return;
	}
	/* MEM[MEM-IDLE-21]: cachebudget singleton maintenance ring ctx (1 KB; BAS_VACUUM strategy) */
	old = MemoryContextSwitchTo(sift_cache_create_context("sift cache maintenance ring"));
	cached_ring = GetAccessStrategy(BAS_VACUUM);
	sift_maint_ring = cached_ring;
	MemoryContextSwitchTo(old);
}

int
sift_pacer_wal_rate_kbps(void)
{
	const int	rate = worker_rate < 0 ? sift_maintenance_wal_rate : worker_rate;
	SiftPacerTelemetry *t = telemetry();
	SiftPaceDecision d = current_for_db(t, MyDatabaseId, false);
	const int	moderate_ceiling = 4096;
	const bool	p0 = rate <= 0 && sift_worker_paced() && sift_worker_tier() == SIFT_TIER_P0;
	int			ceiling = d.mode == SIFT_PACE_FULL ? 8192 : d.mode == SIFT_PACE_MODERATE ? moderate_ceiling : 1024;
	uint64		lag;

	if (rate > 0)
		ceiling = Min(ceiling, rate);
	if (p0)
		ceiling = d.mode == SIFT_PACE_MODERATE ? ceiling * rel_wal_boost_pct(t, queue_rel) / 100 : Max(ceiling, moderate_ceiling);
	if (sift_maint_sync_standby_lag(&lag))
	{
		ceiling = Max(1, ceiling / 2);
		if (!p0 && lag >= SIFT_STANDBY_SLOW_LAG)
			ceiling = Min(ceiling, 1024);
	}
	return ceiling;
}

Size
sift_maint_worker_budget_bytes(int nparticipants, int noperators)
{
	Size		raw = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	int			workers;
	Size		per_worker;

	if (!sift_worker_paced())
		return sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, nparticipants, noperators);
	workers = Max(sift_maint_active_workers(), 1);
	per_worker = raw / ((Size) workers * (Size) Max(nparticipants, 1) * (Size) Max(noperators, 1));
	return Max(per_worker, Min(raw, SIFT_MEM_MIN_MAINT_BYTES));
}

#ifdef SIFT_TESTING
void
sift_pacer_test_state(uint64 *ewma_us, uint64 *base_us)
{
	SiftPacerTelemetry *t = telemetry();
	SiftPacerForeground *fg;
	SiftPacerWorker *w;

	if (!slot_ptrs(t, MyDatabaseId, false, &fg, &w))
	{
		*ewma_us = 0;
		*base_us = 0;
		return;
	}
	*ewma_us = pg_atomic_read_u64(&fg->fg_lat_ewma_us);
	*base_us = pg_atomic_read_u64(&fg->fg_lat_base_us);
}

/* A scan of the foreground took usecs, the window of the last record past: the averages a test feeds do not depend on how fast it runs */
void
sift_pacer_test_note_foreground(int64 usecs)
{
	if (++fg_scans % FOREGROUND_EVERY == 0)
		feed_foreground(MyDatabaseId, usecs, Max(GetCurrentTimestamp(), fg_recorded_at + FG_RECORD_EVERY_US));
}

void
sift_pacer_test_reset(void)
{
	SiftPacerTelemetry *t = telemetry();

	telemetry_counters_init(t);
	for (int i = 0; i < LOCK_YIELD_SLOTS; i++)
	{
		SiftPacerLockYield *y = &t->yield[i];

		SpinLockAcquire(&y->lock);
		y->rel = InvalidOid;
		SpinLockRelease(&y->lock);
	}
	fg_recorded_at = 0;
	fg_recorded_db = InvalidOid;
	fg_scans = 0;
}
#endif
