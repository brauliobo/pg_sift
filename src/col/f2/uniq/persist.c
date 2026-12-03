/*
 * col/f2/uniq/persist.c - Shared DSM cache of per-part UNIQUE Bloom filters for large parts.
 *
 * Immutable parts (>16,384 rows) publish their built Bloom filter into a fixed-size DSM pool
 * keyed by (RelFileLocator, part_gen, min_xid, header_blk). Subsequent writers and backends
 * load the Bloom filter directly without re-scanning the part or heap under DirtySnapshot.
 */
#include "postgres.h"

#include "port/atomics.h"
#include "storage/lwlock.h"

#include "col/dsmreg.h"
#include "col/f2/uniq/persist.h"
#include "core/cachebudget.h"

#define UNIQ_PERSIST_SLOTS		32
#define UNIQ_PERSIST_MAX_BYTES	131072U	/* 128 KB per part Bloom (covers up to 64K-128K rows) */
#define UNIQ_PERSIST_MAX_WORDS	(UNIQ_PERSIST_MAX_BYTES / sizeof(uint64))
#define UNIQ_PERSIST_TRANCHE	"SiftUniqBloom"

typedef struct UniqBloomSlot
{
	bool		in_use;
	RelFileLocator loc;
	SiftUniqPartId id;
	uint32		mask;
	uint32		ntags;
	pg_atomic_uint64 tick;
	uint64		words[UNIQ_PERSIST_MAX_WORDS];
} UniqBloomSlot;

typedef struct UniqBloomPool
{
	int			tranche;
	LWLock		lock;
	pg_atomic_uint64 clock;
	UniqBloomSlot slots[UNIQ_PERSIST_SLOTS];
} UniqBloomPool;

static UniqBloomPool *pool_ptr = NULL;

static void
uniq_pool_init(SIFT_DSM_INIT_ARGS)
{
	UniqBloomPool *u = (UniqBloomPool *) ptr;

	memset(u, 0, sizeof(*u));
	u->tranche = sift_tranche_new(UNIQ_PERSIST_TRANCHE);
	LWLockInitialize(&u->lock, u->tranche);
	pg_atomic_init_u64(&u->clock, 0);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
		pg_atomic_init_u64(&u->slots[i].tick, 0);
}

static UniqBloomPool *
uniq_pool_get(void)
{
	if (pool_ptr == NULL)
	{
		pool_ptr = sift_dsm_try("sift_uniq_bloom_1", sizeof(UniqBloomPool), uniq_pool_init);
		if (pool_ptr != NULL)
			sift_tranche_register(pool_ptr->tranche, UNIQ_PERSIST_TRANCHE);
	}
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
	LWLockAcquire(&u->lock, LW_SHARED);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
	{
		UniqBloomSlot *s = &u->slots[i];

		if (slot_matches(s, loc, id))
		{
			bytes = ((Size) s->mask + 1) / 8;
			m = s->mask;
			nt = s->ntags;
			pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
			break;
		}
	}
	LWLockRelease(&u->lock);
	if (bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES || !sift_cache_room(bytes))
		return false;
	copy = MemoryContextAlloc(cx, bytes);
	LWLockAcquire(&u->lock, LW_SHARED);
	for (int i = 0; i < UNIQ_PERSIST_SLOTS; i++)
	{
		UniqBloomSlot *s = &u->slots[i];

		if (slot_matches(s, loc, id) && ((Size) s->mask + 1) / 8 == bytes)
		{
			memcpy(copy, s->words, bytes);
			pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
			LWLockRelease(&u->lock);
			*bloom = copy;
			*mask = m;
			*ntags = nt;
			return true;
		}
	}
	LWLockRelease(&u->lock);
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
	LWLockAcquire(&u->lock, LW_EXCLUSIVE);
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
		else
		{
			uint64		t = pg_atomic_read_u64(&s->tick);

			if (t < oldest)
			{
				oldest = t;
				victim = i;
			}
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
		pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
		memcpy(s->words, bloom, bytes);
	}
	LWLockRelease(&u->lock);
}
