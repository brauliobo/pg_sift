/*
 * test/unit/core/f2/fsm.c - regression tests for ExtVec 1 GiB+ huge allocations,
 * release_orphans huge allocations, and incremental contiguous run coalescing in sweep.c.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f2/fsm/fsm.c"
#include "core/f2/fsm/shrink.c"

static int	rel_calls;
static Size rel_total;

static void
mock_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid)
{
	rel_calls++;
	rel_total += (Size) n;
}

static uint64
mock_fsm_reclaim(Relation rel)
{
	return 0;
}

#define sift_fsm_release mock_fsm_release
#define sift_fsm_reclaim mock_fsm_reclaim
#include "core/f2/fsm/sweep.c"
#undef sift_fsm_release
#undef sift_fsm_reclaim

bool		sift_standby_conflicts = true;
int			sift_test_tail_wait_gate;
static bool	streaming;
static bool	higher_tier_waiting;
static int	lock_attempts;

bool sift_maint_standby_streams(void) { return streaming; }
bool sift_maint_standby_blocks_tail(void) { return sift_standby_conflicts && sift_maint_standby_streams(); }
bool sift_worker_should_yield(Oid db) { return higher_tier_waiting; }
void sift_maint_step_note_cut(void) {}
void sift_test_hold(int64 key) { SIFT_CHECK(key == 0); }

bool
sift_horizon_vacuum_reading(Relation rel)
{
	return false;
}

bool
ConditionalLockRelation(Relation rel, LOCKMODE mode)
{
	return ++lock_attempts > 1;
}

int
WaitLatch(Latch *latch, int events, long timeout, uint32 wait_event)
{
	streaming = true;
	return WL_LATCH_SET;
}

void
ResetLatch(Latch *latch)
{
}

static void
test_standby_connects_during_retry(void)
{
	RelationData rel = {0};

	const SiftTailShrinkResult result = sift_fsm_tail_lock(&rel, true);

	SIFT_CHECK(result.standby_skipped && !result.lock_skipped);
	SIFT_CHECK(lock_attempts == 1);
}

static void
test_lock_retry_yields(void)
{
	RelationData rel = {0};

	streaming = false;
	lock_attempts = 0;
	higher_tier_waiting = true;
	const SiftTailShrinkResult result = sift_fsm_tail_lock(&rel, true);

	SIFT_CHECK(result.lock_skipped && !result.standby_skipped);
	SIFT_CHECK(lock_attempts == 1 && !streaming);
}

static void
extvec_grow_huge(void *arg)
{
	ExtVec	   *e = arg;

	sift_fsm_extvec_add(e, 10, 1, InvalidFullTransactionId);
	e->n = e->max;
	sift_fsm_extvec_add(e, 20, 1, InvalidFullTransactionId);
}

/* ExtVec.{n,max} are Size and grow past 1 GiB (67.1M * 16 B) without repalloc crash */
static void
test_extvec_huge(void)
{
	ExtVec		e = {0};
	Size		half_gib_elems = (Size) 1 << 25;	/* 33.55M * 16 B = 512 MiB */

	SIFT_CHECKF(sizeof(e.n) == sizeof(Size) && sizeof(e.max) == sizeof(Size),
				"ExtVec.{n,max} must be Size (got %zu, %zu)", sizeof(e.n), sizeof(e.max));
	e.max = half_gib_elems;
	e.n = half_gib_elems;
	e.v = MemoryContextAllocHuge(CurrentMemoryContext, e.max * sizeof(SiftFsmExtent));
	SIFT_CHECKF(pgshim_try(extvec_grow_huge, &e),
				"ExtVec must grow past 1 GiB via huge realloc (%s)", pgshim_errmsg);
	SIFT_CHECK(e.max == ((Size) 1 << 27));
	SIFT_CHECK(e.v[half_gib_elems].start == 10 && e.v[(Size) 1 << 26].start == 20);
	pfree(e.v);
}

typedef struct ReleaseOrphansArg
{
	Sweep	   *s;
	ExtVec	   *orphans;
	uint64		blocks;
} ReleaseOrphansArg;

static void
run_release_orphans(void *arg)
{
	ReleaseOrphansArg *a = arg;

	a->blocks = release_orphans(a->s, a->orphans);
}

/* release_orphans handles > 134.2M extents (> 1 GiB SiftExtent array) via huge alloc */
static void
test_release_orphans_huge(void)
{
	Size		cnt = ((Size) 1 << 27) + 1; /* 134,217,729 * 8 B = 1.07 GiB > MaxAllocSize */
	ExtVec		orphans = {.n = cnt, .max = cnt};
	Sweep		s = {0};
	ReleaseOrphansArg arg = {.s = &s, .orphans = &orphans};

	orphans.v = calloc(cnt, sizeof(SiftFsmExtent));
	SIFT_CHECK(orphans.v != NULL);
	orphans.v[0] = (SiftFsmExtent) {.start = 10, .nblocks = 2};
	orphans.v[cnt - 1] = (SiftFsmExtent) {.start = 50, .nblocks = 3};
	rel_calls = 0;
	rel_total = 0;
	SIFT_CHECKF(pgshim_try(run_release_orphans, &arg),
				"release_orphans must handle >1 GiB extent arrays (%s)", pgshim_errmsg);
	SIFT_CHECK(arg.blocks == 5 && rel_calls >= 1 && rel_total == cnt);
	free(orphans.v);
}

/* hold() in sweep.c coalesces contiguous ascending and descending runs incrementally without hiding overlaps */
static void
test_sweep_coalesce(void)
{
	Sweep		s = {.meta = {.high_water = 50000}};
	ExtVec		orphans = {0};
	uint64		blocks = 0;

	for (BlockNumber b = 100; b < 10100; b++)
		hold(&s, SIFT_BLK_FSM_LIST, b, 1);
	for (BlockNumber b = 30000; b > 20000; b--)
		hold(&s, SIFT_BLK_PART, b, 1);
	SIFT_CHECKF(s.held.n == 2, "20,000 contiguous blocks coalesced to %zu extents (expected 2)", (size_t) s.held.n);
	SIFT_CHECK(s.held.v[0].start == 100 && s.held.v[0].nblocks == 10000);
	SIFT_CHECK(s.held.v[1].start == 20001 && s.held.v[1].nblocks == 10000);

	/* Gap [0, 100), [10100, 20001), [30001, 50000) -> 3 orphan runs */
	SIFT_CHECK(orphan_runs(&s, &orphans, &blocks));
	SIFT_CHECK(orphans.n == 3);
	SIFT_CHECK(blocks == 100 + 9901 + 19999);
	pfree(orphans.v);

	/* Overlapping hold() must NOT be coalesced and must fail orphan_runs() */
	hold(&s, SIFT_BLK_FSM_LIST, 40000, 5);
	hold(&s, SIFT_BLK_FSM_LIST, 40004, 2);
	orphans = (ExtVec) {0};
	SIFT_CHECKF(!orphan_runs(&s, &orphans, &blocks), "overlapping extents must still be detected by orphan_runs");
	pfree(s.held.v);
}

int
main(void)
{
	test_extvec_huge();
	test_release_orphans_huge();
	test_sweep_coalesce();
	test_standby_connects_during_retry();
	test_lock_retry_yields();
	return sift_check_summary();
}
