#include "core/host.h"

#include "core/shm/manifest_int.h"

/* The pins that found a snapshot are counted by the backend and added to the slot in runs of HITS_EVERY: a pin writes no line that the readers of the slot share */
#define HITS_EVERY		64

static struct
{
	SiftShmIndexSlot *slot;
	uint32		n;
} pending_hits;

void
sift_shm_manifest_hits_flush(void)
{
	if (pending_hits.n > 0)
		pg_atomic_fetch_add_u64(&pending_hits.slot->snap_hits, pending_hits.n);
	pending_hits.n = 0;
}

void
sift_shm_manifest_hits_note(SiftShmIndexSlot *s)
{
	if (pending_hits.slot != s)
	{
		sift_shm_manifest_hits_flush();
		pending_hits.slot = s;
	}
	if (++pending_hits.n == HITS_EVERY)
		sift_shm_manifest_hits_flush();
}

bool
sift_shm_manifest_pin_stat(const RelFileLocator *locator, uint64 *hits, uint64 *misses)
{
	Table	   *t;
	SiftShmIndexMeta meta;
	SiftShmIndexSlot *s;

	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL || (s = sift_shm_slot_lookup(t, locator, &meta)) == NULL)
		return false;
	*hits = pg_atomic_read_u64(&s->snap_hits) + (pending_hits.slot == s ? pending_hits.n : 0);
	*misses = pg_atomic_read_u64(&s->snap_misses);
	return true;
}

void
sift_shm_manifest_pin_totals(uint64 *hits, uint64 *misses)
{
	Table	   *t;

	*hits = *misses = 0;
	if (!sift_shm_manifest_enabled() || (t = sift_shm_registry()) == NULL)
		return;
	for (int i = 0; i < SIFT_SHM_MANIFEST_SLOTS; i++)
	{
		*hits += pg_atomic_read_u64(&t->slot[i].snap_hits);
		*misses += pg_atomic_read_u64(&t->slot[i].snap_misses);
	}
	*hits += pending_hits.n;
}
