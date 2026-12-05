/*
 * test/unit/col/f2/cube/merge_par.c - the plan of a parallel scope merge (col/f2/cube/merge_par.c) fills its last two slots with a heavy key and
 * the keys before it only when no key follows: with keys left after, its items stay within SIFT_SCOPE_PAR_MERGE_MAX_ITEMS and still cover every key.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/cube/merge_par.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define NP			22
#define TOTAL_W		100000
#define NTAIL		3

/* Light keys that each close an item (1, then the weight that just passes the target), up to MAX_ITEMS - 2 items, then a heavy key and NTAIL absent keys */
static uint32
boundary_weights(uint64 *w)
{
	const uint64 heavy = TOTAL_W / (2 * NP);
	uint64		rem = TOTAL_W,
				cur = 0;
	uint32		n = 0,
				nitems = 0;

	while (nitems < SIFT_SCOPE_PAR_MERGE_MAX_ITEMS - 2)
	{
		uint32		slots = SIFT_SCOPE_PAR_MERGE_MAX_ITEMS - nitems;
		uint64		target = Max((uint64) 1, (rem + slots - 1) / slots);
		uint64		k = cur == 0 || cur >= target ? 1 : Min(heavy, target - cur + 1);

		w[n++] = k;
		rem -= k;
		if (cur > 0 && cur + k > target)
		{
			nitems++;
			cur = k;
		}
		else if ((cur += k) >= target)
		{
			nitems++;
			cur = 0;
		}
	}
	w[n++] = rem;
	for (uint32 i = 0; i < NTAIL; i++)
		w[n++] = 0;
	return n;
}

static void
test_heavy_key_in_last_two_slots(void)
{
	uint64		w[2 * SIFT_SCOPE_PAR_MERGE_MAX_ITEMS + NTAIL];
	uint32		nkeys = boundary_weights(w);
	int64	   *keys = palloc(sizeof(int64) * nkeys);
	SiftScopeL2Root *roots = palloc0(sizeof(SiftScopeL2Root) * nkeys);
	SiftScopeMeta *meta = palloc0(sizeof(SiftScopeMeta));
	SiftScopePairMap pm = {.nkeys = nkeys,.scope_keys = keys};
	SiftScopeBuildSpec spec = {0};
	SiftScopeMergeSrc src = {.meta = meta};
	SiftScopeMergeJob job = {.spec = &spec,.pm = &pm,.src = &src,.nsrc = 1};
	SiftScopeParMergePlan *plan = palloc(sizeof(SiftScopeParMergePlan));
	bool		seen[SIFT_SCOPE_PAR_MERGE_MAX_ITEMS] = {0};
	uint32		next = 0;

	for (uint32 o = 0; o < nkeys; o++)
	{
		keys[o] = 1000 + o;
		if (w[o] > 0)
			roots[meta->hdr.nkeys++] = (SiftScopeL2Root) {.scope_key = keys[o],.l1_count = (uint32) w[o]};
	}
	meta->hdr.nl1_nodes = 1000;
	meta->roots = roots;
	SIFT_CHECK(sift_scope_par_merge_plan(&job, NP, plan));
	SIFT_CHECKF(plan->nitems == SIFT_SCOPE_PAR_MERGE_MAX_ITEMS, "the plan fills its slots: %u items", plan->nitems);
	for (uint32 i = 0; i < Min(plan->nitems, SIFT_SCOPE_PAR_MERGE_MAX_ITEMS); i++)
	{
		SIFT_CHECKF(plan->items[i].key_lo == next && plan->items[i].key_hi > next, "item %u covers [%u, %u) after %u", i,
					plan->items[i].key_lo, plan->items[i].key_hi, next);
		next = plan->items[i].key_hi;
		SIFT_CHECKF(plan->order[i] < plan->nitems && !seen[plan->order[i]], "order %u names item %u once", i, plan->order[i]);
		if (plan->order[i] < SIFT_SCOPE_PAR_MERGE_MAX_ITEMS)
			seen[plan->order[i]] = true;
	}
	SIFT_CHECKF(next == nkeys, "the items cover every key: %u of %u", next, nkeys);
	SIFT_CHECKF(pg_atomic_read_u32(&plan->next_order) == 0, "the steal counter starts at 0");
}

int
main(void)
{
	test_heavy_key_in_last_two_slots();
	return sift_check_summary();
}
