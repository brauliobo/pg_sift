#include "postgres.h"
#include "fast.h"
#include "col/dictcache.c"
#include "table/f2/gcache.c"

static void
pinned(uint32 n, bool all)
{
	DictEnt    *dict = calloc(n, sizeof(*dict));
	GEntry	   *gran = calloc(n, sizeof(*gran));

	for (uint32 i = 0; i < n; i++)
	{
		sift_lru_add(&lru, &dict[i].node, all || i + 1 < n);
		sift_lru_add(&eviction, &gran[i].hold.node, all || i + 1 < n);
	}
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
	{
		sift_steps[SIFT_STEP_DICT_VICTIM_INSPECT] = 0;
		sift_steps[SIFT_STEP_GCACHE_VICTIM_INSPECT] = 0;
		REQUIRE(dict_victim() == (all ? NULL : &dict[n - 1]));
		REQUIRE(victim() == (all ? NULL : &gran[n - 1]));
		SIFT_ASSERT_STEPS_LE(DICT_VICTIM_INSPECT, 1);
		SIFT_ASSERT_STEPS_LE(GCACHE_VICTIM_INSPECT, 1);
	}
	OP_END();
	REQUIRE(all || (sift_steps[SIFT_STEP_DICT_VICTIM_INSPECT] && sift_steps[SIFT_STEP_GCACHE_VICTIM_INSPECT]));
	lru = (SiftPinLru) {0};
	eviction = (SiftPinLru) {0};
	free(gran);
	free(dict);
}

static void run_cache_pinned_prefix(uint32 n) { pinned(n, false); }
static void run_cache_all_pinned(uint32 n) { pinned(n, true); }

FAST_CASE(cache_pinned_prefix, "dictionary and granule victims after held entries");
FAST_CASE(cache_all_pinned, "no eligible victim");
