#include "postgres.h"
#include "core/retry.h"
#include "fast.h"

volatile sig_atomic_t InterruptPending;

extern void *sift_test_tid_index_new(const uint64 *ends, uint32 n);
extern uint32 sift_test_tid_index_visit(const void *ix, uint64 lo, uint64 hi);
extern void sift_test_tid_index_free(void *ix);

static void
probe(uint32 n, bool overlap, bool restart)
{
	uint64	   *ends = malloc(n * sizeof(uint64));
	uint64		hits = 0;
	void	   *ix;

	for (uint32 i = 0; i < n; i++)
		ends[i] = overlap ? n : i;
	ix = sift_test_tid_index_new(ends, n);
	OP_BEGIN();
	for (uint32 i = 0; i < (overlap ? 1 : n); i++)
	{
		uint64		key = overlap ? n : i;

		sift_steps[SIFT_STEP_LOCATE_RETRY] = 0;
		SIFT_RETRY_LOOP(attempt, 2)
		{
			SIFT_STEP(LOCATE_RETRY);
			hits += sift_test_tid_index_visit(ix, key, key);
			if (!restart || attempt)
				break;
		}
		SIFT_ASSERT_STEPS_LE(LOCATE_RETRY, 2);
	}
	OP_END();
	REQUIRE(hits == n * (restart ? 2 : 1));
	sift_test_tid_index_free(ix);
	free(ends);
}

static void run_locate_disjoint(uint32 n) { probe(n, false, false); }
static void run_locate_overlap(uint32 n) { probe(n, true, false); }
static void run_locate_retry(uint32 n) { probe(n, false, true); }

FAST_CASE(locate_disjoint, "one interval per address");
FAST_CASE(locate_overlap, "all intervals covering one address");
FAST_CASE(locate_retry, "second pass after publication");
