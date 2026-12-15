/*
 * agg/group/dist_dict.c - the (group, code) pairs of a COUNT(DISTINCT) of a set of keys whose rows are codes of the dictionary of their part (SVEC_DICT32): a pair already
 * seen does not make its string again. The pairs of a (set, slot) persist across the batches of a part in a table of fixed size, each entry tagged with the epoch it was
 * written in: a new part dictionary, or a new generation of the group table (its groups went and their numbers will name others: a spill, a recycle, the export of a worker),
 * starts a new epoch, so that nothing is zeroed but on the wraparound of the epoch. The table is a cache: a pair it lost is added again to the exact set, which counts it
 * once. Equal codes of one dictionary are equal bytes, so whatever the collation says equal of two strings, the pairs it skips are pairs the exact set already holds.
 */
#include "postgres.h"

#include "agg/dictseen.h"
#include "agg/group/int.h"

#define DICT_PAIRS_CAP		(4 * SIFT_VEC_LEN)
#define DICT_PAIRS_PROBE	8

typedef struct AggDictPairs
{
	uint64		pair[DICT_PAIRS_CAP];
	uint32		epoch[DICT_PAIRS_CAP];
	uint32		cur;
	uint64		gen;			/* the dictionary of the epoch: its part generation, its code count and its byte count */
	uint32		n;
	uint32		bytes;
	uint32		ht_gen;			/* the generation of the group table whose numbers the pairs hold */
} AggDictPairs;

static void
pairs_next_epoch(AggDictPairs *p)
{
	if (++p->cur == 0)
	{
		memset(p->epoch, 0, sizeof(p->epoch));
		p->cur = 1;
	}
}

/* The pairs of the slot, in the epoch of the dictionary src and of the groups of the table: a part generation of 0 names no part, so its pairs last one batch */
static AggDictPairs *
pairs_of(SiftAggGroup *g, AggSet *set, uint32 slot, const SiftDictSrc *src)
{
	AggDictPairs *p;

	if (set->dstate.dpairs == NULL)
		set->dstate.dpairs = MemoryContextAllocZero(g->cx, g->ndist * sizeof(AggDictPairs *));
	p = set->dstate.dpairs[slot];
	if (p == NULL)
		p = set->dstate.dpairs[slot] = MemoryContextAllocZero(g->cx, sizeof(AggDictPairs));
	if (src->gen == 0 || p->cur == 0 || p->gen != src->gen || p->n != src->n || p->bytes != src->off[src->n] || p->ht_gen != set->ht.gen)
	{
		pairs_next_epoch(p);
		p->gen = src->gen;
		p->n = src->n;
		p->bytes = src->off[src->n];
		p->ht_gen = set->ht.gen;
	}
	return p;
}

/* Whether the pair was seen in the epoch; else it is noted, over the first entry of its probe when they all hold other pairs of the epoch */
static bool
pairs_seen(AggDictPairs *p, uint64 pair)
{
	const uint32 mask = DICT_PAIRS_CAP - 1;
	const uint32 home = (uint32) sift_aggk_hash1(pair) & mask;

	for (uint32 d = 0; d < DICT_PAIRS_PROBE; d++)
	{
		const uint32 i = (home + d) & mask;

		if (p->epoch[i] != p->cur)
		{
			p->epoch[i] = p->cur;
			p->pair[i] = pair;
			return false;
		}
		if (p->pair[i] == pair)
			return true;
	}
	p->pair[home] = pair;
	return false;
}

void
group_dist_dict_rows(SiftAggGroup *g, AggSet *set, int j, SiftVec *const *argvec, uint16 n)
{
	const SiftAggCall *a = &g->spec->agg[j];
	const SiftVec *v = argvec[j];
	const uint32 *codes = v->data;
	const SiftKeyDict *kd = v->dict;
	const SiftDictSrc src = {.gen = kd->gen,.n = kd->d.n,.off = kd->d.off,.bytes = kd->d.bytes};
	AggDictPairs *p = pairs_of(g, set, (uint32) g->dslot[j], &src);

	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!group_row_takes(g, a, r) || !is_valid(v, r) || pairs_seen(p, ((uint64) g->slots[k]->ext_idx << 32) | codes[r]))
			continue;
		group_dist_row_to_dist(g, set, j, argvec, r, g->slots[k]);
	}
}

void
group_dist_dict_pairs_free(SiftAggGroup *g, AggSet *set)
{
	for (int k = 0; set->dstate.dpairs != NULL && k < g->ndist; k++)
		if (set->dstate.dpairs[k] != NULL)
			pfree(set->dstate.dpairs[k]);
	if (set->dstate.dpairs != NULL)
		pfree(set->dstate.dpairs);
	set->dstate.dpairs = NULL;
}
