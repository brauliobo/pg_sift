#include "postgres.h"
#include "core/retry.h"
#include "fast.h"
#include "host_pg/f2_root_pg_locate.c"

uint64_t	sift_backend_visits[SIFT_RESOURCE_COUNT];
uint64_t	sift_steps[SIFT_STEP_COUNT];
int64_t		sift_limit_eff[SIFT_LIM_COUNT] = {[SIFT_LIM_retry_tries] = 64};
volatile sig_atomic_t InterruptPending;

static bool
count_slot(const TidSlot *slot, void *arg)
{
	(*(int *) arg)++;
	return false;
}

static void
probe(uint32 n, bool overlap, bool restart)
{
	TidIndex	ix = {.n = n,.slots = calloc(n, sizeof(TidSlot))};
	uint64	   *ends = malloc(n * sizeof(uint64));
	int			hits = 0;

	for (uint32 i = 0; i < n; i++)
	{
		ix.slots[i].tid_min = i;
		ends[i] = ix.slots[i].tid_max = overlap ? n : i;
	}
	ix.tree = tree_build(CurrentMemoryContext, ends, n);
	OP_BEGIN();
	for (uint32 i = 0; i < (overlap ? 1 : n); i++)
	{
		uint64		key = overlap ? n : i;

		sift_steps[SIFT_STEP_LOCATE_RETRY] = 0;
		SIFT_LOCATE_ATTEMPTS(attempt)
		{
			SIFT_STEP(LOCATE_RETRY);
			tid_index_visit(&ix, key, key, count_slot, &hits);
			if (!restart || attempt)
				break;
		}
		SIFT_ASSERT_STEPS_LE(LOCATE_RETRY, 2);
	}
	OP_END();
	REQUIRE(hits == n * (restart ? 2 : 1));
	pfree(ix.tree.max);
	free(ends);
	free(ix.slots);
}

static void run_locate_disjoint(uint32 n) { probe(n, false, false); }
static void run_locate_overlap(uint32 n) { probe(n, true, false); }
static void run_locate_retry(uint32 n) { probe(n, false, true); }

FAST_CASE(locate_disjoint, "one interval per address");
FAST_CASE(locate_overlap, "all intervals covering one address");
FAST_CASE(locate_retry, "second pass after publication");
