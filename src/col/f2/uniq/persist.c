/*
 * col/f2/uniq/persist.c - Shared DSM cache of per-part UNIQUE Bloom filters for large parts.
 *
 * Immutable parts (>16,384 rows) publish their built Bloom filter into a fixed-size DSM pool
 * keyed by (RelFileLocator, part_gen, min_xid, header_blk). Subsequent writers and backends
 * load the Bloom filter directly without re-scanning the part or heap under DirtySnapshot.
 */
#include "postgres.h"

#include "storage/spin.h"

#include "col/dsmreg.h"
#include "col/f2/uniq/persist.h"
#include "core/cachebudget.h"

#define UNIQ_PERSIST_SLOTS		32
#define UNIQ_PERSIST_MAX_BYTES	131072U	/* 128 KB per part Bloom (covers up to 64K-128K rows) */
#define UNIQ_PERSIST_MAX_WORDS	(UNIQ_PERSIST_MAX_BYTES / sizeof(uint64))

typedef struct UniqBloomSlot
{
	bool		in_use;
	RelFileLocator loc;
	SiftUniqPartId id;
	uint32		mask;
	uint32		ntags;
	uint64		tick;
	uint64		words[UNIQ_PERSIST_MAX_WORDS];
} UniqBloomSlot;

typedef struct UniqBloomPool
{
	slock_t		lock;
	uint64		clock;
	UniqBloomSlot slots[UNIQ_PERSIST_SLOTS];
} UniqBloomPool;

static UniqBloomPool *pool_ptr = NULL;

static void
uniq_pool_init(void *p)
{
	UniqBloomPool *u = (UniqBloomPool *) p;

	memset(u, 0, sizeof(*u));
	SpinLockInit(&u->lock);
}

static UniqBloomPool *
uniq_pool_get(void)
{
	if (pool_ptr == NULL)
		pool_ptr = sift_dsm_try("sift_uniq_bloom_1", sizeof(UniqBloomPool), uniq_pool_init);
	return pool_ptr;
}

static bool
slot_matches(const UniqBloomSlot *s, const RelFileLocator *loc, const SiftUniqPartId *id)
{
	return s->in_use && RelFileLocatorEquals(s->loc, *loc) &&
		s->id.gen == id->gen && s->id.xmin == id->xmin && s->id.blk == id->blk;
}

bool
sift_uniq_persist_load(const RelFileLocator *loc, const SiftUniqPartId *id, MemoryContext cx, uint64 **bloom, uint32 *mask, uint32 *ntags)
{
	UniqBloomPool *u = uniq_pool_get();
	Size		bytes = 0;
	uint32		m = 0,
				nt = 0;
	uint64	   *copy = NULL;

	if (u == NULL)
		return false;
	SpinLockAcquire(&u->lock);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
	{
		UniqBloomSlot *s = &u->slots[i];

		if (slot_matches(s, loc, id))
		{
			bytes = ((Size) s->mask + 1) / 8;
			m = s->mask;
			nt = s->ntags;
			s->tick = ++u->clock;
			break;
		}
	}
	SpinLockRelease(&u->lock);
	if (bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES || !sift_cache_room(bytes))
		return false;
	copy = MemoryContextAlloc(cx, bytes);
	SpinLockAcquire(&u->lock);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
	{
		UniqBloomSlot *s = &u->slots[i];

		if (slot_matches(s, loc, id) && ((Size) s->mask + 1) / 8 == bytes)
		{
			memcpy(copy, s->words, bytes);
			s->tick = ++u->clock;
			SpinLockRelease(&u->lock);
			*bloom = copy;
			*mask = m;
			*ntags = nt;
			return true;
		}
	}
	SpinLockRelease(&u->lock);
	pfree(copy);
	return false;
}

void
sift_uniq_persist_store(const RelFileLocator *loc, const SiftUniqPartId *id, const uint64 *bloom, uint32 mask, uint32 ntags)
{
	UniqBloomPool *u = uniq_pool_get();
	Size		bytes = ((Size) mask + 1) / 8;
	int			victim = -1;
	uint64		oldest = UINT64_MAX;

	if (u == NULL || bloom == NULL || bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES)
		return;
	SpinLockAcquire(&u->lock);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
	{
		UniqBloomSlot *s = &u->slots[i];

		if (slot_matches(s, loc, id))
		{
			victim = i;
			break;
		}
		if (!s->in_use)
		{
			victim = i;
			oldest = 0;
		}
		else if (s->tick < oldest)
		{
			oldest = s->tick;
			victim = i;
		}
	}
	if (victim >= 0)
	{
		UniqBloomSlot *s = &u->slots[victim];

		s->in_use = true;
		s->loc = *loc;
		s->id = *id;
		s->mask = mask;
		s->ntags = ntags;
		s->tick = ++u->clock;
		memcpy(s->words, bloom, bytes);
	}
	SpinLockRelease(&u->lock);
}
