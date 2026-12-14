#include "postgres.h"

#include "core/cache_slot.h"
#include "op_counters.h"

static uint64 callbacks;

static void
release_slot(SiftCacheSlot *slot)
{
	callbacks++;
	slot->in_use = false;
}

static void
run_cache_eviction(uint32_t n)
{
	SiftCacheSlot slots[64] = {0};
	SiftPinCache cache = SIFT_PIN_CACHE(slots, release_slot);

	for (int i = 0; i < cache.n; i++)
	{
		slots[i] = (SiftCacheSlot) {.used = i,.in_use = true,.pins = i == 0};
		sift_lru_add(&cache.lru, &slots[i].node, slots[i].pins != 0);
	}
	callbacks = 0;
	sift_test_victim_visits = 0;
	OP_BEGIN();
	for (uint32_t i = 0; i < n; i++)
	{
		SiftCacheSlot *victim = &slots[1 + i % (cache.n - 1)];

		if (sift_pin_cache_oldest(&cache) != i + 1 || !sift_pin_cache_evict_one(&cache) || victim->in_use)
			abort();
		victim->used = cache.n + i;
		victim->in_use = true;
		sift_lru_add(&cache.lru, &victim->node, false);
	}
	OP_END();
	if (callbacks != n || sift_test_victim_visits != 2 * n || !slots[0].in_use)
		abort();
}

const ScalingCase case_cache_eviction = {
	.name = "cache_eviction", .under_test = "core/cache_slot.c, evictions x4",
	.n_small = 128, .factor = 4, .run = run_cache_eviction,
	GATES({OP_STEPS, 5.5, NULL}, {OP_CMPS, 5.5, NULL}),
};
