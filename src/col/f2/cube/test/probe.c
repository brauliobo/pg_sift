/*
 * col/f2/cube/test/probe.c - the scenario of sift._test_scope_summary (col/f2/cube/test/core.c) for a pair map that asks its source for the keys of a member: it answers as the map that holds the pairs.
 */
/* check-memory: allow-allocs the arrays follow the pairs of a synthetic relation of a few thousand rows that a test builds */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/scope/probe.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/probe.h"
#include "col/f2/cube/test/world.h"

extern void scope_scenario_probed(TCheck *t);

static SiftScopePairMap *
probed_of(SiftScopeMemberKey *pairs, uint32 n)
{
	SiftMemTracker mem;
	SiftScopeSpool *rows, *keys;
	SiftScopePairMap *pm;

	sift_mem_init(&mem, "scope probe test", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	rows = sift_scope_spool_new(&mem);
	keys = sift_scope_spool_new(&mem);
	sift_scope_spool_index(rows, keys);
	for (uint32 i = 0; i < n; i++)
		sift_scope_spool_put(rows, pairs[i].member, pairs[i].key);
	pm = sift_f2s_pair_pages(rows, keys, false);
	sift_scope_spool_free(rows);
	sift_scope_spool_free(keys);
	sift_mem_end(&mem);
	return pm;
}

void
scope_scenario_probed(TCheck *t)
{
	const uint32 n = 3000;
	SiftScopeMemberKey *pairs = palloc(sizeof(*pairs) * n);
	SiftScopePairMap *held,
			   *probed;
	int64		first = 0;

	for (uint32 i = 0; i < n; i++)
		pairs[i] = (SiftScopeMemberKey) {(int64) TRAND(t, 700) * 3, (int64) TRAND(t, 40) * 11 - 100};
	held = sift_spm_build(memcpy(palloc(sizeof(*pairs) * n), pairs, sizeof(*pairs) * n), n, false);
	probed = probed_of(pairs, n);
	for (int64 member = -5; member < 2200; member++)
	{
		uint64		lo = 0,
					hi = 0,
					plo = 0,
					phi = 0;
		bool		has = sift_spm_find(held, member, &lo, &hi),
					phas = sift_spm_find(probed, member, &plo, &phi);

		TCHK(t, has == phas && hi - lo == phi - plo, "member %lld: the held map has %llu keys, the probed one %llu", (long long) member, (unsigned long long) (hi - lo), (unsigned long long) (phi - plo));
		for (uint64 q = 0; has && phas && q < hi - lo; q++)
			TCHK(t, sift_spm_key_of(held, held->key_ordinals[lo + q]) == sift_spm_key_of(probed, sift_spm_ordinal_at(probed, plo + q)), "member %lld: key %llu differs", (long long) member, (unsigned long long) q);
		TCHK(t, sift_spm_primary_key(held, member, NULL) == sift_spm_primary_key(probed, member, NULL), "member %lld: the primary key differs", (long long) member);
	}
	for (int64 lo = -10; lo < 2300; lo += 37)
		for (int64 width = 0; width < 40; width += 13)
			TCHK(t, sift_spm_range_hits(held, lo, lo + width) == sift_spm_range_hits(probed, lo, lo + width), "range [%lld, %lld] differs", (long long) lo, (long long) (lo + width));
	TCHK(t, sift_spm_single_pct(held) == sift_spm_single_pct(probed) && sift_spm_cluster_auto(held) == sift_spm_cluster_auto(probed), "the clustering of the probed map differs");
	TCHK(t, sift_spm_first_multi(held, &first) == sift_spm_first_multi(probed, &first), "the first member of two keys differs");
	{
		int64		want[3] = {held->scope_keys[0], held->scope_keys[held->nkeys / 2], held->scope_keys[held->nkeys - 1]};
		SiftScopePairMap *sub = sift_spm_probed_subset(probed, want, lengthof(want));

		TCHK(t, sub->nkeys <= lengthof(want), "probed subset has %u keys", sub->nkeys);
		for (int64 member = -5; member < 2200; member++)
		{
			SiftScopeOwners it = sift_spm_owners(sub, member);
			uint32		ord, count = 0, exp = 0;

			while (sift_spm_next(&it, &ord))
			{
				TCHK(t, ord < sub->nkeys && sift_spm_owns_key(held, member, sift_spm_key_of(sub, ord)), "wrong subset ordinal");
				count++;
			}
			for (uint32 w = 0; w < sub->nkeys; w++)
				exp += sift_spm_owns_key(held, member, sub->scope_keys[w]);
			TCHK(t, count == exp, "subset member %lld: expected %u keys, got %u", (long long) member, exp, count);
		}
		sift_spm_free(sub);
	}
	OUTL(t, "probed members=%u pairs=%llu", held->nmembers, (unsigned long long) held->npairs);
	sift_spm_free(probed);
	sift_spm_free(held);
}

#endif
