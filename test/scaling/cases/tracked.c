#include "postgres.h"
#include "fast.h"
#include "core/cachebudget.c"

static void
run_cache_context_callbacks(uint32 n)
{
	MemoryContextData ctx = {0};
	MemoryContextCallback *callbacks = calloc(n, sizeof(*callbacks));
	TrackedEntry *te = palloc0(sizeof(*te));

	for (uint32 i = 0; i < n; i++)
	{
		callbacks[i].next = ctx.reset_cbs;
		ctx.reset_cbs = &callbacks[i];
	}
	te->cx = &ctx;
	ntracked = nbuckets = 1;
	buckets = palloc0(sizeof(*buckets));
	link_entry(te, buckets, nbuckets);
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
	{
		sift_steps[SIFT_STEP_TRACKED_CONTEXT_LOOKUP] = 0;
		REQUIRE(find_any_tracked_entry(&ctx) == te);
		SIFT_ASSERT_STEPS_LE(TRACKED_CONTEXT_LOOKUP, 1);
		SIFT_ASSERT_STEPS_LE(TRACKED_CALLBACK_VISIT, 0);
	}
	OP_END();
	REQUIRE(sift_steps[SIFT_STEP_TRACKED_CONTEXT_LOOKUP] == 1);
	release_tracking_entry(te);
	free(callbacks);
}

static void
reset_entries(uint32 n, bool stale)
{
	MemoryContextData *ctx = calloc(n, sizeof(*ctx));
	CacheContainer owner = {.cx = &ctx[0]};
	TrackedEntry **slots = calloc(n, sizeof(*slots));

	nbuckets = 2 * n;
	buckets = palloc0(nbuckets * sizeof(*buckets));
	ntracked = n;
	for (uint32 i = 0; i < n; i++)
	{
		TrackedEntry *te = slots[i] = palloc0(sizeof(*te));

		te->cx = &ctx[i];
		te->owner = &owner;
		link_entry(te, buckets, nbuckets);
		dlist_push_head(&active_entries, &te->active_node);
		if (stale)
			detach_tracked_entry(te);
	}
	OP_BEGIN();
	for (uint32 i = 0; i < n; i++)
		entry_reset_cb(slots[i]);
	RESOLVE_RESETS();
	OP_END();
	REQUIRE(!ntracked && !pending_entry_resets && !buckets && dlist_is_empty(&active_entries));
	free(slots);
	free(ctx);
}

static void run_cache_reset_batch(uint32 n) { reset_entries(n, false); }
static void run_cache_stale_release(uint32 n) { reset_entries(n, true); }

FAST_CASE(cache_context_callbacks, "tracked context with unrelated callbacks");
FAST_CASE(cache_reset_batch, "resolve a batch of deleted contexts");
FAST_CASE(cache_stale_release, "release detached entries");
