#include "col/f2/preagg/engine.h"
#include "core/hash.h"

#ifdef SIFT_TESTING
int64		sift_preagg_engine_probes;
#endif

struct SiftPreaggSlot
{
	uint64		hash;
	uint64		group;
};

static void
sift_preagg_rehash(SiftPreaggEngine *e)
{
	const uint64 cap = e->capacity == 0 ? 64 : e->capacity * 2;
	/* check-memory: allow bounded by the caller's granule cell limit or working memory budget */
	SiftPreaggSlot *slots = MemoryContextAllocHuge(e->cx, (Size) cap * sizeof(*slots));

	memset(slots, 0, (Size) cap * sizeof(*slots));
	for (uint64 i = 0; i < e->capacity; i++)
		if (e->slots[i].group != 0)
		{
			const SiftPreaggSlot entry = e->slots[i];
			uint64		at = entry.hash & (cap - 1);

			while (slots[at].group != 0)
				at = (at + 1) & (cap - 1);
			slots[at] = entry;
		}
	if (e->slots != NULL)
		pfree(e->slots);
	e->slots = slots;
	e->capacity = cap;
}

uint64
sift_preagg_engine_group(SiftPreaggEngine *e, uint64 hash, const void *key, SiftPreaggKeyEqual equal,
						 SiftPreaggGroupInit init, uint64 limit)
{
	uint64		at;

	if (e->last_group != 0 && e->last_hash == hash && equal(key, e->last_group - 1))
		return e->last_group - 1;
#ifdef SIFT_TESTING
	sift_preagg_engine_probes++;
#endif
	if (e->capacity == 0)
		sift_preagg_rehash(e);
	at = hash & (e->capacity - 1);
	for (; e->slots[at].group != 0; at = (at + 1) & (e->capacity - 1))
		if (e->slots[at].hash == hash && equal(key, e->slots[at].group - 1))
		{
			e->last_hash = hash;
			e->last_group = e->slots[at].group;
			return e->slots[at].group - 1;
		}
	if (e->ngroups == limit)
		return PG_UINT64_MAX;
	if (e->ngroups == e->capacity / 2)
	{
		sift_preagg_rehash(e);
		for (at = hash & (e->capacity - 1); e->slots[at].group != 0; at = (at + 1) & (e->capacity - 1))
			;
	}
	if (init != NULL)
		init(key, e->ngroups);
	e->slots[at] = (SiftPreaggSlot) {.hash = hash,.group = ++e->ngroups};
	e->last_hash = hash;
	e->last_group = e->ngroups;
	return e->ngroups - 1;
}

uint64
sift_preagg_key_hash(uint16 nullmask, const int64 *key, int ndims)
{
	uint64		h = sift_fmix64(nullmask + 1);

	for (int d = 0; d < ndims; d++)
		h = sift_fmix64(h ^ (uint64) key[d]) + d;
	return h;
}
