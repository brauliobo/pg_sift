/*
 * test/unit/core/maint/preempt_pacer.c - Verify P0 starvation yield signaling and fast-lane slot reservation.
 */
#define SIFT_SHM_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/maint/sched.c"
#include "core/maint/sched_dispatch.c"
#include "core/maint/sched_index.c"
#include "core/maint/sched_pick.c"
#include "core/maint/jobs.c"
#include "core/maint/db.c"
#include "core/maint/sched_purge.c"
#include "core/maint/sched_reap.c"
#include "core/maint/snapshot.c"

sem_t		sift_shm_sems[SIFT_SHM_MAX_PROCS];
__thread int sift_shm_procno;
__thread sigjmp_buf *sift_shm_jmp;

static TimestampTz clock_now = 1000000;
static int	spawns;
static bool spawn_ok = true;
static Oid	last_spawn_db = InvalidOid;
static int	starved_by_tier[SIFT_TIERS];
static int	cleared_by_tier[SIFT_TIERS];
static Oid	deferred_db = InvalidOid;
static Oid	deferred_lo = InvalidOid;
static Oid	deferred_hi = InvalidOid;
static Oid	last_defer_db = InvalidOid;
static int	defer_calls = 0;
static SiftMaintShmem *m;

void sift_horizon_ring_init(SiftStandbyHorizon *r) { memset(r, 0, sizeof(*r)); }
void sift_shm_wake(int procno) {}
void sift_shm_before_exit(void (*fn) (int, Datum)) {}

static TimestampTz host_now(void) { return clock_now; }
static int host_pid(void) { return 4242; }
static bool host_alive(int pid) { return true; }
static bool host_spawn(Oid db, SiftMaintTicket t) { spawns++; last_spawn_db = db; return spawn_ok; }
static void host_wake(int procno) {}
static bool
host_defer_cold(Oid db)
{
	last_defer_db = db;
	defer_calls++;
	if (OidIsValid(deferred_db) && db == deferred_db)
		return true;
	return OidIsValid(deferred_lo) && db >= deferred_lo && db <= deferred_hi;
}
static void host_starved(SiftPacerTier tier, Oid db, TimestampTz now) { starved_by_tier[tier]++; }
static void host_clear_starved(SiftPacerTier tier, Oid db, TimestampTz now) { cleared_by_tier[tier]++; }
static bool host_yield(SiftPacerTier tier, TimestampTz now) { return false; }
static int host_bgw(void) { return 0; }

static const SiftMaintHost host = {
	.now = host_now, .self_pid = host_pid, .pid_alive = host_alive, .spawn = host_spawn,
	.wake = host_wake, .defer_cold = host_defer_cold, .note_starved = host_starved,
	.clear_starved = host_clear_starved,
	.should_yield = host_yield, .bgworkers_in_use = host_bgw
};

static void
fresh(uint32 max_workers)
{
	free(m);
	SIFT_CHECK(posix_memalign((void **) &m, PG_CACHE_LINE_SIZE, sizeof(SiftMaintShmem)) == 0);
	sift_maint_shmem_init(m, 1, max_workers, 1000);
	spawns = 0;
	spawn_ok = true;
	last_spawn_db = InvalidOid;
	defer_calls = 0;
	deferred_db = InvalidOid;
	deferred_lo = InvalidOid;
	deferred_hi = InvalidOid;
	last_defer_db = InvalidOid;
	memset(starved_by_tier, 0, sizeof(starved_by_tier));
	memset(cleared_by_tier, 0, sizeof(cleared_by_tier));
}

static SiftMaintEnq
enq(Oid db, Oid rel, SiftMaintKind kind)
{
	SiftMaintReq r = {.db = db, .rel = rel, .kind = kind, .tier = SIFT_MAINT_TIER_DEFAULT};

	return sift_maint_enqueue(m, &host, &r);
}

/* Urgent P0 L0 flush / pend-del fold must signal note_starved(P0) even when the DB already has a busy worker. */
static void
test_p0_signals_yield_when_db_busy(void)
{
	SiftMaintTicket t;
	SiftMaintClaim c;

	/* 1 worker in DB 5 actively running a P1 compaction on rel 1; P0 SLAB_FLUSH arrives on rel 2. */
	fresh(1);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);

	SIFT_CHECK(enq(5, 2, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"P0 SLAB_FLUSH waiting behind busy P1 compaction on same DB must call note_starved(P0) (got %d)",
				starved_by_tier[SIFT_TIER_P0]);

	/* Also verify same-relation blocking: P0 PEND_DEL_FOLD arrives on rel 1 (stepped behind P1 compaction on rel 1). */
	fresh(2);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);
	SIFT_CHECK(enq(5, 1, SIFT_MK_PEND_DEL_FOLD) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"P0 PEND_DEL_FOLD blocked on same relation as active P1 compaction must call note_starved(P0) (got %d)",
				starved_by_tier[SIFT_TIER_P0]);
}

/* With max_maint_workers >= 2, at least 1 fast-lane worker slot is reserved for P0/P1. */
static void
test_fast_lane_reserved_for_p0_p1(void)
{
	SiftMaintTicket t0;
	SiftMaintClaim c;

	fresh(2);
	SIFT_CHECK(enq(5, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SPLIT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(6, 3, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);

	/* Cold P2/P3 work may take at most cap - 1 = 1 slot. */
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED, "first cold worker spawns");
	SIFT_CHECKF(sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED,
				"second slot must stay reserved as fast-lane for P0/P1 when max_maint_workers=2 (spawns=%d)", spawns);
	SIFT_CHECK(spawns == 1);

	/* Urgent P0 arrives: immediately claims the reserved fast-lane slot alongside active cold worker! */
	SIFT_CHECK(enq(5, 10, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED,
				"P0 must immediately spawn on reserved fast-lane slot alongside cold worker");
	SIFT_CHECK(spawns == 2);

	/* Also verify claim_next does not let a second worker claim cold work when cap - 1 cold jobs are already running. */
	fresh(2);
	t0 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t0.worker >= 0 && sift_maint_worker_started(m, t0, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SPLIT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier >= SIFT_TIER_P2);
	/* Second worker trying to claim while 1 cold job is running with max_workers=2 must NOT take a 2nd cold job. */
	SIFT_CHECKF(!sift_maint_claim(m, &host, 5, true, &c),
				"second worker must leave fast-lane free instead of claiming a 2nd cold job");
	/* But if P0 arrives, it CAN claim P0 immediately! */
	SIFT_CHECK(enq(5, 3, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P0,
				"fast-lane worker claims P0 immediately alongside running cold job");
}

/* Per-DB defer_cold(Oid db): throttling DB 5 defers only DB 5's cold work while DB 6's cold work still runs. */
static void
test_per_db_defer_cold_isolation(void)
{
	SiftMaintKick k;

	fresh(2);
	deferred_db = 5;
	SIFT_CHECK(enq(5, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	k = sift_maint_kick(m, &host);
	SIFT_CHECKF(k == SIFT_KICK_DEFERRED && last_defer_db == 5 && spawns == 0,
				"throttled DB 5 cold work must be deferred by db Oid (k=%d, last_db=%u, spawns=%d)",
				(int) k, last_defer_db, spawns);

	/* Enqueue cold work on quiet DB 6: launcher skips deferred DB 5 and spawns for DB 6. */
	SIFT_CHECK(enq(6, 2, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	k = sift_maint_kick(m, &host);
	SIFT_CHECKF(k == SIFT_KICK_SPAWNED && spawns == 1 && last_defer_db == 6,
				"quiet DB 6 cold work must still spawn while DB 5 is deferred (k=%d, spawns=%d, last_db=%u)",
				(int) k, spawns, last_defer_db);
}

/* Without a launcher a deferred request starts the worker of its database, which waits the deferral out; a launcher comes back for it on its own */
static void
test_dynamic_deferred_starts_worker(void)
{
	SiftMaintReq r = {.db = 5, .rel = 1, .kind = SIFT_MK_TAIL_SHRINK, .tier = SIFT_MAINT_TIER_DEFAULT};

	fresh(2);
	deferred_db = 5;
	SIFT_CHECKF(sift_maint_request(m, &host, SIFT_MAINT_MODE_LAUNCHER, &r) == SIFT_ENQ_QUEUED && spawns == 0,
				"the launcher, not the request, comes back for deferred work (spawns=%d)", spawns);

	fresh(2);
	deferred_db = 5;
	SIFT_CHECK(sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(spawns == 1 && sift_maint_due_soon(m, &host, 5), "deferred work of DB 5 must start a worker that stays (spawns=%d)", spawns);
	r.rel = 2;
	SIFT_CHECKF(sift_maint_request(m, &host, SIFT_MAINT_MODE_DYNAMIC, &r) == SIFT_ENQ_QUEUED && spawns == 1,
				"a database with a worker gets no second one (spawns=%d)", spawns);
}

/* Unserved-DB P0 preemption: neither an aged lower-tier job on an unserved DB nor a lower-tier unserved DB
 * may suppress note_starved(SIFT_TIER_P0) when a P0 claim waits behind a lower-tier claim. */
static void
test_unserved_db_p0_preemption(void)
{
	SiftMaintTicket t;
	SiftMaintClaim c;

	/* Case 1: DB 5 runs P1 (max_workers=1); unserved DB 6 has aged P2 AND fresh P0 -> must starve P0, not P2! */
	fresh(1);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);
	SIFT_CHECK(enq(6, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	clock_now += (SIFT_MAINT_STARVED_NAPS + 2) * (TimestampTz) m->naptime_ms * 1000;
	SIFT_CHECK(enq(6, 2, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"unserved DB 6 P0 alongside aged P2 must call note_starved(P0) (got P0=%d, P2=%d)",
				starved_by_tier[SIFT_TIER_P0], starved_by_tier[SIFT_TIER_P2]);

	/* Case 2: DB 5 runs P1 (max_workers=1); served DB 5 has P0 AND unserved DB 7 has P2 -> must starve P0! */
	fresh(1);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.tier == SIFT_TIER_P1);
	SIFT_CHECK(enq(7, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	(void) sift_maint_kick(m, &host);
	SIFT_CHECKF(starved_by_tier[SIFT_TIER_P0] > 0,
				"served DB 5 P0 alongside unserved DB 7 P2 must call note_starved(P0) (got P0=%d)",
				starved_by_tier[SIFT_TIER_P0]);
}

/* DB #65+ bypass guard (SIFT_MAINT_DEFER_DBS_MAX), starvation override, and bounded probing. */
static void
test_defer_dbs_cap_and_starvation(void)
{
	SiftMaintKick k;

	/* Exact boundary check: at_limit (64 deferred DBs) + DB #65 (over_limit) + quiet DB 5000. */
	fresh(2);
	deferred_lo = 100;
	deferred_hi = 100 + SIFT_MAINT_DEFER_DBS_MAX;	/* 65 deferred DBs: 100..164 */
	for (Oid db = deferred_lo; db <= deferred_hi; db++)
		SIFT_CHECK(enq(db, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5000, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);

	/* Quiet DB 5000 must be picked unless bloom collides; DB #65 (164) must never bypass defer_cold. */
	k = sift_maint_kick(m, &host);
	SIFT_CHECKF(k == SIFT_KICK_SPAWNED && spawns == 1 && last_defer_db == 5000,
				"quiet DB 5000 must run past 65 deferred DBs without #65 bypassing (k=%d, spawns=%d, last=%u)",
				(int) k, spawns, last_defer_db);

	/* Bounded probe scaling: 2*SIFT_MAINT_DEFER_DBS_MAX deferred DBs hits cold_exhausted in bounded calls. */
	fresh(2);
	deferred_lo = 100;
	deferred_hi = 100 + 2 * SIFT_MAINT_DEFER_DBS_MAX + 5;
	for (Oid db = deferred_lo; db <= deferred_hi; db++)
		SIFT_CHECK(enq(db, 1, SIFT_MK_TAIL_SHRINK) == SIFT_ENQ_QUEUED);
	k = sift_maint_kick(m, &host);
	SIFT_CHECK(k == SIFT_KICK_DEFERRED && spawns == 0);
	SIFT_CHECKF(defer_calls <= 2 * SIFT_MAINT_DEFER_DBS_MAX + 16,
				"defer_cold probes must stay bounded (calls=%d)", defer_calls);

	/* Starvation override: deferred cold work runs once age >= SIFT_MAINT_DEFER_STARVE_US. */
	clock_now += SIFT_MAINT_DEFER_STARVE_US - 10;
	k = sift_maint_kick(m, &host);
	SIFT_CHECKF(k == SIFT_KICK_DEFERRED && spawns == 0, "below starvation age must remain deferred");
	clock_now += 20;
	k = sift_maint_kick(m, &host);
	SIFT_CHECKF(k == SIFT_KICK_SPAWNED && spawns == 1,
				"aged cold job past SIFT_MAINT_DEFER_STARVE_US must override deferral (k=%d, spawns=%d)",
				(int) k, spawns);
}

/* SIFT_MAINT_REL_HOLDS (64) cap enforcement: at_limit vs over_limit, refcounting, and slot reuse. */
static void
test_rel_hold_bounds(void)
{
	fresh(2);
	SIFT_CHECK(!sift_maint_rel_hold(m, &host, InvalidOid, 1, 0));
	SIFT_CHECK(!sift_maint_rel_hold(m, &host, 5, InvalidOid, 0));
	for (Oid r = 1; r <= SIFT_MAINT_REL_HOLDS; r++)
		SIFT_CHECKF(sift_maint_rel_hold(m, &host, 5, r, (int) r),
					"hold %u within SIFT_MAINT_REL_HOLDS must succeed", r);
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS);

	/* 65th distinct relation over_limit fails cleanly without overflow. */
	SIFT_CHECK(!sift_maint_rel_hold(m, &host, 5, SIFT_MAINT_REL_HOLDS + 1, 99));
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS);

	/* Existing (db, rel, pid) re-hold succeeds at capacity and preserves count. */
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, 1, 1));
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS);
	sift_maint_rel_release(m, &host, 5, 1);
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS);
	sift_maint_rel_release(m, &host, 5, 1);
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS - 1);

	/* Released slot becomes available for rel #65. */
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, SIFT_MAINT_REL_HOLDS + 1, 99));
	SIFT_CHECK(m->rel_holds_active == SIFT_MAINT_REL_HOLDS);
}

static void
test_worker_modes(void)
{
	int			cap = sift_maint_effective_max(2, 8, 0);

	SIFT_CHECK(cap == 2);
	SIFT_CHECK(sift_maint_mode(true, false, true, cap) == SIFT_MAINT_MODE_DYNAMIC);
	SIFT_CHECK(sift_maint_mode(true, true, true, cap) == SIFT_MAINT_MODE_LAUNCHER);
	SIFT_CHECK(sift_maint_mode(true, false, false, cap) == SIFT_MAINT_MODE_LOCAL);
	SIFT_CHECK(sift_maint_mode(false, true, true, cap) == SIFT_MAINT_MODE_OFF);
	SIFT_CHECK(sift_maint_mode(true, true, true, sift_maint_effective_max(2, 1, 0)) == SIFT_MAINT_MODE_OFF);
	SIFT_CHECK(sift_maint_mode(true, false, true, sift_maint_effective_max(2, 8, 6)) == SIFT_MAINT_MODE_OFF);
}

static void
test_vacuum_preserves_new_and_refreshed_requests(void)
{
	SiftMaintReq r = {.db = 7,.rel = 1,.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P1,.part_id = 1};
	SiftMaintReq del = {.db = 7,.rel = 1,.kind = SIFT_MK_PEND_DEL_FOLD,.tier = SIFT_TIER_P0,.part_id = 1};
	SiftMaintClaim c;
	uint64 sweep_seq;

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &del) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 7, 1, 0));
	sweep_seq = sift_maint_request_seq(m);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &del) == SIFT_ENQ_COALESCED);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	sift_maint_rel_purge_vacuum(m, 7, 1, sweep_seq);
	sift_maint_rel_release(m, &host, 7, 1);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == del.kind && c.part_id == del.part_id);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == r.kind && c.part_id == r.part_id);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
}

static void
test_upgrade(void)
{
	SiftMaintReq r = {.db = 5,.rel = 1,.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT};

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	r.tier = SIFT_TIER_P0;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "a raised tier is an upgrade");
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
}

static void
test_tail_cycle_coalescing(void)
{
	SiftMaintClaim claim;
	SiftMaintReq req = {.db = 5,.rel = 1,.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT};
	const int	steps = 4;

	fresh(4);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &req) == SIFT_ENQ_QUEUED);
	for (int cycle = 0; cycle < 2; cycle++)
		for (int step = 0; step < steps; step++)
		{
			SIFT_CHECK(sift_maint_claim(m, &host, req.db, true, &claim));
			SIFT_CHECK(claim.rel == req.rel && claim.cursor.active == (step > 0));
			SiftMaintCursor cursor = claim.cursor;

			cursor.active = step + 1 < steps;
			if (cycle == 0 && step + 1 < steps)
				SIFT_CHECK(sift_maint_enqueue(m, &host, &req) == SIFT_ENQ_COALESCED);
			bool more = sift_maint_tail_cycle_more(&cursor);

			sift_maint_cursor_save(&m->slot[claim.slot], &m->cursor[claim.slot], &cursor);
			SIFT_CHECK(sift_maint_complete(m, &host, &claim, more ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE));
			if (cycle == 0 && step + 1 < steps)
				SIFT_CHECK(sift_maint_enqueue(m, &host, &req) == SIFT_ENQ_COALESCED);
		}
	SIFT_CHECK(!sift_maint_claim(m, &host, req.db, true, &claim));
}

static void
test_rel_has_other(void)
{
	SiftMaintClaim c = {0};
	SiftMaintReq r1 = {.db = 5, .rel = 200, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_TIER_P1, .part_id = 1};
	SiftMaintReq r2 = {.db = 5, .rel = 200, .kind = SIFT_MK_COMPACT_PART, .tier = SIFT_TIER_P1, .part_id = 2};

	fresh(4);
	SIFT_CHECK(!sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, 1));
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r1) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, c.part_id));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(!sift_maint_rel_has_other(m, 5, 200, SIFT_MK_COMPACT_PART, c.part_id));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

static SiftMaintStep
step_done(const SiftMaintClaim *claim pg_attribute_unused(), void *arg pg_attribute_unused())
{
	return SIFT_MSTEP_DONE;
}

/* Single-worker dynamic mode: PICK_STARVED yield retires despite remaining DB work and hands off to the starved DB. */
static void
test_dynamic_starved_retire_and_handoff(void)
{
	SiftMaintTicket t;
	bool		yielded = false;
	int			ran;

	fresh(1);
	t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(6, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	clock_now += (SIFT_MAINT_STARVED_NAPS + 2) * (TimestampTz) m->naptime_ms * 1000;

	ran = sift_maint_run(m, &host, 5, 16, step_done, NULL, &yielded);
	SIFT_CHECKF(ran == 1 && yielded, "sift_maint_run must yield after 1 step when DB 6 is starved (ran=%d yielded=%d)", ran, yielded);
	SIFT_CHECKF(!sift_maint_worker_handoff(m, &host, &t, 5, 4242, 1, false),
				"without yield, due-soon work on DB 5 keeps the dynamic worker");

	/* When PG has no spare worker slot (spawn_ok=false), keep DB 5's worker alive for its due-soon work */
	spawn_ok = false;
	SIFT_CHECKF(!sift_maint_worker_handoff(m, &host, &t, 5, 4242, 1, true),
				"when handoff spawn fails, dynamic worker must stay alive for DB 5 due-soon work");
	SIFT_CHECK(pg_atomic_read_u32(&m->active_workers) == 1 && m->worker[t.worker].db == 5);

	/* Once PG can spawn a replacement worker, PICK_STARVED yield hands off to starved DB 6 despite due-soon DB 5 work */
	spawn_ok = true;
	spawns = 0;
	last_spawn_db = InvalidOid;
	SIFT_CHECKF(sift_maint_worker_handoff(m, &host, &t, 5, 4242, 1, true),
				"on PICK_STARVED yield with spare PG slot, dynamic worker must hand off to DB 6");
	SIFT_CHECKF(spawns == 1 && last_spawn_db == 6 && m->worker[t.worker].db == 6,
				"dynamic handoff must spawn starved DB 6 (spawns=%d db=%u)", spawns, last_spawn_db);
}

static void
test_pacer_deferral_rechecks_before_storage_deferral(void)
{
	const SiftMaintSkip reasons[] = {SIFT_SKIP_PACER_OLTP, SIFT_SKIP_UNSETTLED_DV};
	SiftMaintClaim c;

	for (int i = 0; i < lengthof(reasons); i++)
	{
		fresh(4);
		(void) enq(5, 1, SIFT_MK_COMPACT_PART);
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
		m->slot[c.slot].last_skip = reasons[i];
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));
		SIFT_CHECK(!sift_maint_has_work(m, &host, 5, true));
		clock_now += SIFT_MAINT_BUSY_US;
		SIFT_CHECK(sift_maint_has_work(m, &host, 5, true) == (reasons[i] == SIFT_SKIP_PACER_OLTP));
	}
}

/* Derived incremental vs rebuild fairness: idle fast-slot borrow, P0 preemption, max_derived_workers=0, and WRR. */
static void
test_derived_fair_quanta_and_fast_borrow(void)
{
	SiftMaintTicket t1;
	SiftMaintClaim c_reb, c_inc;
	int			served = 0;

	/* 1. max_workers=2, max_derived_workers=1: active heavy rebuild allows 7 incremental jobs via idle fast-slot borrow. */
	sift_max_derived_workers = 1;
	fresh(2);
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(t1.worker >= 0 && sift_maint_worker_started(m, t1, 5, 4242, 1));
	SIFT_CHECK(enq(5, 100, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c_reb) && c_reb.rel == 100);
	/* Mark in-flight derived job as heavy scope rebuild (phase = SCOPE_REFRESH). */
	m->slot[c_reb.slot].phase = SIFT_PHASE_SCOPE_REFRESH;

	for (Oid r = 201; r <= 207; r++)
		SIFT_CHECK(enq(5, r, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	/* Second worker spawns via borrowed fast slot while P0 is absent. */
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED && spawns == 1,
				"incremental derived work must borrow idle fast slot when P0 is absent (spawns=%d)", spawns);
	/* All 7 incremental jobs can be claimed and completed while heavy rebuild remains in-flight. */
	while (sift_maint_claim(m, &host, 5, true, &c_inc))
	{
		SIFT_CHECK(c_inc.rel >= 201 && c_inc.rel <= 207);
		SIFT_CHECK(sift_maint_complete(m, &host, &c_inc, SIFT_MSTEP_DONE));
		served++;
	}
	SIFT_CHECKF(served == 7, "all 7 incremental derived jobs must complete while rebuild is active (served=%d)", served);

	/* 2. P0 demand immediately suppresses fast-slot borrowing and claims P0 first. */
	SIFT_CHECK(enq(5, 208, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 300, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c_inc) && c_inc.tier == SIFT_TIER_P0 && c_inc.rel == 300);
	SIFT_CHECK(sift_maint_complete(m, &host, &c_inc, SIFT_MSTEP_DONE));
	/* Complete rebuild with SIFT_MSTEP_MORE to classify it as multi-quantum heavy rebuild. */
	SIFT_CHECK(sift_maint_complete(m, &host, &c_reb, SIFT_MSTEP_MORE));
	SIFT_CHECK(m->slot[c_reb.slot].quanta == 1);

	/* 3. WRR on single worker: 3 incremental quanta then 1 heavy rebuild quantum. */
	fresh(1);
	SIFT_CHECK(enq(5, 100, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c_reb) && c_reb.rel == 100);
	SIFT_CHECK(sift_maint_complete(m, &host, &c_reb, SIFT_MSTEP_MORE));
	for (Oid r = 201; r <= 204; r++)
		SIFT_CHECK(enq(5, r, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	for (int k = 0; k < SIFT_MAINT_DERIVED_WRR_WEIGHT; k++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c_inc) && c_inc.rel >= 201);
		SIFT_CHECK(sift_maint_complete(m, &host, &c_inc, SIFT_MSTEP_DONE));
	}
	SIFT_CHECKF(sift_maint_claim(m, &host, 5, true, &c_reb) && c_reb.rel == 100,
				"heavy rebuild must get WRR turn after %d incremental quanta (got rel=%u)",
				SIFT_MAINT_DERIVED_WRR_WEIGHT, c_reb.rel);
	SIFT_CHECK(sift_maint_complete(m, &host, &c_reb, SIFT_MSTEP_DONE));

	/* 4. max_derived_workers = 0 disables both rebuild and incremental derived work. */
	sift_max_derived_workers = 0;
	fresh(2);
	SIFT_CHECK(enq(5, 201, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c_inc));
	sift_max_derived_workers = 1;
}

/* Claiming the last queued request of a tier clears its starvation mark; claiming while another remains does not. */
static void
test_starved_cleared_on_tier_drain(void)
{
	SiftMaintClaim c1, c2;

	fresh(2);
	SIFT_CHECK(enq(5, 100, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 101, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c1) && c1.tier == SIFT_TIER_P0);
	SIFT_CHECKF(cleared_by_tier[SIFT_TIER_P0] == 0,
				"first P0 claim while another P0 remains queued must not clear starvation (got %d)",
				cleared_by_tier[SIFT_TIER_P0]);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c2) && c2.tier == SIFT_TIER_P0);
	SIFT_CHECKF(cleared_by_tier[SIFT_TIER_P0] == 1,
				"claiming the last queued P0 request must clear starvation (got %d)",
				cleared_by_tier[SIFT_TIER_P0]);
	SIFT_CHECK(sift_maint_complete(m, &host, &c1, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_complete(m, &host, &c2, SIFT_MSTEP_DONE));
}

/* A throttled/deferred DB caps concurrent maintenance workers at 1: no 2nd spawn while throttled, and excess workers retire cleanly. */
static void
test_throttled_db_single_worker_cap(void)
{
	SiftMaintTicket t0,
				t1;
	SiftMaintClaim c;

	/* 1. Throttled DB 5 with 1 active worker must not spawn a 2nd worker for more P0/P1 work, while quiet DB 6 still spawns. */
	fresh(3);
	deferred_db = 5;
	t0 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	SIFT_CHECK(t0.worker >= 0 && sift_maint_worker_started(m, t0, 5, 5100, 1));
	SIFT_CHECK(enq(5, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECKF(sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED && spawns == 0,
				"throttled DB 5 with 1 worker must not spawn a 2nd worker (spawns=%d)", spawns);
	/* Even on a fairness turn (PICK_STARVED), a throttled DB with 1 worker must not spawn a 2nd worker. */
	m->spawn_seq = SIFT_MAINT_FAIR_EVERY - 1;
	clock_now += SIFT_MAINT_STARVED_NAPS * (int64) m->naptime_ms * 1000 + 1;
	SIFT_CHECKF(sift_maint_kick(m, &host) != SIFT_KICK_SPAWNED && spawns == 0,
				"throttled DB 5 must not spawn a 2nd worker on a starved fairness turn (spawns=%d)", spawns);
	SIFT_CHECK(enq(6, 3, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED && spawns == 1,
				"quiet DB 6 must still spawn while DB 5 is throttled (spawns=%d)", spawns);

	/* 2. Excess worker on a throttled DB retires atomically while the earliest worker stays alive. */
	fresh(2);
	t0 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P0);
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P1);
	SIFT_CHECK(t0.worker == 0 && t1.worker == 1);
	SIFT_CHECK(sift_maint_worker_started(m, t0, 5, 5200, 1));
	SIFT_CHECK(sift_maint_worker_started(m, t1, 5, 5201, 2));
	SIFT_CHECK(!sift_maint_worker_has_earlier(m, t0.worker, 5));
	SIFT_CHECK(sift_maint_worker_has_earlier(m, t1.worker, 5));
	SIFT_CHECK(!sift_maint_worker_retire_throttled(m, t0.worker, 5200));
	SIFT_CHECK(sift_maint_worker_retire_throttled(m, t1.worker, 5201));
	SIFT_CHECK(sift_maint_db_workers(m, 5) == 1);
	SIFT_CHECK(!sift_maint_worker_retire_throttled(m, t0.worker, 5200));
}

/*
 * 1. When a lower-scored step (compact_l2) holds the only worker for a database, a higher-scored
 *    derived_refresh queued in the same database triggers sift_maint_preempting_slot();
 *    equal/lower scores or an idle worker on the database do not.
 * 2. When heavy slots are full (e.g. a starting P1 worker) and P0 is absent, dynamic dispatch
 *    still borrows the idle fast slot for a queued incremental derived_refresh.
 */
static void
test_preempting_slot_and_fast_borrow_dispatch(void)
{
	SiftMaintTicket t1;
	SiftMaintClaim c;

	sift_max_derived_workers = 1;
	fresh(1);
	t1 = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
	SIFT_CHECK(t1.worker >= 0 && sift_maint_worker_started(m, t1, 5, 4242, 1));
	SIFT_CHECK(enq(5, 100, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	/* No other work queued: must not yield. */
	SIFT_CHECK(sift_maint_preempting_slot(m, 5, c.preempt_score, clock_now) < 0);
	/* Equal-scored compact_l2 on sibling rel: must not yield. */
	SIFT_CHECK(enq(5, 101, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_preempting_slot(m, 5, c.preempt_score, clock_now) < 0);
	/* Higher-scored derived_refresh (score > compact_l2) with no idle DB worker: must yield. */
	SIFT_CHECK(enq(5, 200, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_preempting_slot(m, 5, c.preempt_score, clock_now) >= 0);
	/* Reverse direction: derived_refresh running does not yield to lower-scored compact_l2. */
	SIFT_CHECK(sift_maint_preempting_slot(m, 5, sift_maint_score(SIFT_TIER_P2, 799), clock_now) < 0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Dynamic dispatch with max_workers=2: P1 queued ahead of derived_incr spawns both heavy + borrowed fast workers. */
	fresh(2);
	SIFT_CHECK(enq(5, 100, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 200, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	sift_maint_dispatch(m, &host, SIFT_MAINT_MODE_DYNAMIC, InvalidOid);
	SIFT_CHECKF(spawns == 2,
				"dynamic dispatch must borrow idle fast slot for derived_incr when heavy P1 is queued (spawns=%d)",
				spawns);

	/* Cross-DB: DB 5 holds heavy slot with P1 queued, unserved DB 6 has derived_incr -> borrows fast slot for DB 6. */
	fresh(2);
	SIFT_CHECK(enq(5, 100, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(6, 200, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	sift_maint_dispatch(m, &host, SIFT_MAINT_MODE_DYNAMIC, InvalidOid);
	SIFT_CHECKF(spawns == 2,
				"cross-DB dynamic dispatch must borrow idle fast slot for unserved derived_incr (spawns=%d)",
				spawns);
}

static SiftMaintStep
next_quantum(const SiftMaintClaim *c, void *arg)
{
	int *left = arg;

	sift_maint_progress(m, c, SIFT_PHASE_PREAGG, 1, *left, 4096, &(SiftMaintLive) {.wal_bytes = 8192});
	return --*left > 0 ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
}

static void
test_continuations_keep_a_visible_service_deadline(void)
{
	SiftMaintReq r = {.db = 5, .rel = 100, .kind = SIFT_MK_DERIVED_REFRESH,
		.tier = SIFT_MAINT_TIER_DEFAULT, .part_key.refresh = {1, 100, 1800000}};
	SiftMaintRow row;
	SiftMaintStatus status;
	int left = 4, probes = 0, stalled = 0;
	bool yielded;

	fresh(2);
	deferred_db = 5;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	clock_now += 1800 * USECS_PER_SEC;
	SIFT_CHECK(sift_maint_run(m, &host, 5, 1, next_quantum, &left, &yielded) == 1);
	SIFT_CHECK(sift_maint_snapshot(m, &host, &row, &status) == 1);
	SIFT_CHECK(row.done == 1 && row.bytes_written == 4096);
	while (probes < 40 && left > 0)
	{
		clock_now += 30 * USECS_PER_SEC;
		probes++;
		if (sift_maint_run(m, &host, 5, 1, next_quantum, &left, &yielded) == 0)
		{
			SIFT_CHECK(sift_maint_snapshot(m, &host, &row, &status) == 1);
			stalled += row.last_skip == SIFT_SKIP_NONE && row.not_before == 0;
		}
	}
	fprintf(stderr, "four checkpoints: probes=%d silent=%d claims=%llu\n", probes, stalled,
			(unsigned long long) m->stats.claimed);
	SIFT_CHECK(left == 0 && m->stats.claimed == 4);
	SIFT_CHECKF(stalled == 0, "explain all pacer waits, missing=%d", stalled);
	SIFT_CHECKF(probes <= 15, "three continuations should need at most five probes each, got %d", probes);
}

/*
 * A resumed derived refresh picked on its weighted turn keeps it while a same-tier sibling that just completed is queued again,
 * whether the sibling would borrow an idle fast slot or take a free derived slot; due P0 work still cuts the step short.
 */
static void
test_resumed_refresh_keeps_its_fair_turn(void)
{
	static const struct
	{
		int			workers;
		int			derived;
	}			capacity[] = {{2, 1}, {1, 2}};

	for (int k = 0; k < lengthof(capacity); k++)
	{
		SiftMaintTicket t;
		SiftMaintClaim c;
		int			by;

		sift_max_derived_workers = capacity[k].derived;
		fresh(capacity[k].workers);
		t = sift_maint_worker_reserve(m, &host, 5, SIFT_TIER_P2);
		SIFT_CHECK(t.worker >= 0 && sift_maint_worker_started(m, t, 5, 4242, 1));
		SIFT_CHECK(enq(5, 100, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
		SIFT_CHECK(enq(5, 201, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
		for (int turn = 0; turn < SIFT_MAINT_DERIVED_WRR_WEIGHT; turn++)
		{
			SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 201);
			SIFT_CHECK(enq(5, 201, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_COALESCED);
			SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
		}
		SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100 && c.quanta == 1);
		by = sift_maint_preempting_slot(m, 5, c.preempt_score, clock_now);
		SIFT_CHECKF(by < 0, "workers=%d: resumed refresh keeps its turn while a sibling waits (preempt_score=%u, by rel %u)",
					capacity[k].workers, c.preempt_score, by < 0 ? 0 : m->slot[by].rel);
		SIFT_CHECK(enq(5, 300, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
		by = sift_maint_preempting_slot(m, 5, c.preempt_score, clock_now);
		SIFT_CHECKF(by >= 0 && m->slot[by].kind == SIFT_MK_SLAB_FLUSH, "workers=%d: due P0 work cuts the resumed refresh short",
					capacity[k].workers);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
}

/* A continuation keeps the time it waited in the queue across MORE: only the time it ran is not wait, and its claim holds that age */
static void
test_continuation_keeps_wait_age(void)
{
	SiftMaintClaim c;
	TimestampTz queued_at;

	sift_max_derived_workers = 1;
	fresh(1);
	queued_at = clock_now;
	SIFT_CHECK(enq(5, 100, SIFT_MK_DERIVED_REFRESH) == SIFT_ENQ_QUEUED);
	clock_now += 2 * SIFT_MAINT_AGE_QUANTUM_US;
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	clock_now += USECS_PER_SEC;
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	SIFT_CHECKF(c.enqueued_at == queued_at + USECS_PER_SEC, "a continuation keeps its wait age (waited %lld us)",
				(long long) (clock_now - c.enqueued_at));
	SIFT_CHECK(c.preempt_score == sift_maint_aged_score(sift_maint_score(SIFT_TIER_P2, 0), SIFT_TIER_P2, c.enqueued_at, clock_now));
	SIFT_CHECK(c.preempt_score > sift_maint_score(SIFT_TIER_P2, 1000));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_upgrade();
	test_tail_cycle_coalescing();
	test_rel_has_other();
	test_dynamic_starved_retire_and_handoff();
	test_p0_signals_yield_when_db_busy();
	test_starved_cleared_on_tier_drain();
	test_preempting_slot_and_fast_borrow_dispatch();
	test_pacer_deferral_rechecks_before_storage_deferral();
	test_fast_lane_reserved_for_p0_p1();
	test_derived_fair_quanta_and_fast_borrow();
	test_resumed_refresh_keeps_its_fair_turn();
	test_continuation_keeps_wait_age();
	test_per_db_defer_cold_isolation();
	test_dynamic_deferred_starts_worker();
	test_vacuum_preserves_new_and_refreshed_requests();
	test_unserved_db_p0_preemption();
	test_defer_dbs_cap_and_starvation();
	test_rel_hold_bounds();
	test_worker_modes();
	test_throttled_db_single_worker_cap();
	test_continuations_keep_a_visible_service_deadline();
	free(m);
	return sift_check_summary();
}
