/*
 * col/f2/uniq/persist.c - Sharded DSM cache of per-part UNIQUE Bloom filters for large parts.
 *
 * Immutable parts (>16,384 rows) publish their built Bloom filter into a 16-shard DSM pool
 * (2-way LRU per shard = 32 slots, ~4 MB fixed, accounted in SIFT_SHM_MANIFEST via budget.h)
 * keyed by (RelFileLocator, part_gen, min_xid, header_blk). Independent per-shard LWLocks
 * eliminate cross-part serialization during 128 KB memcpy reads/writes.
 */
#include "postgres.h"

#include "port/atomics.h"
#include "storage/lwlock.h"

#include "core/shm/dsmreg.h"
#include "col/f2/uniq/persist.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/shm/budget.h"

#define UNIQ_PERSIST_SHARDS		16
#define UNIQ_PERSIST_WAYS		2
#define UNIQ_PERSIST_MAX_BYTES	131072U	/* 128 KB per part Bloom (covers up to 64K-128K rows) */
#define UNIQ_PERSIST_MAX_WORDS	(UNIQ_PERSIST_MAX_BYTES / sizeof(uint64))
#define UNIQ_PERSIST_DSM_NAME	"sift_uniq_bloom_1"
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

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) UniqBloomShard
{
	LWLockPadded lock;
	UniqBloomSlot slots[UNIQ_PERSIST_WAYS];
} UniqBloomShard;

typedef struct UniqBloomPool
{
	int			tranche;
	pg_atomic_uint64 clock pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 stores;
	pg_atomic_uint64 hits;
	UniqBloomShard shard[UNIQ_PERSIST_SHARDS];
} UniqBloomPool;

static UniqBloomPool *pool_ptr = NULL;

static inline uint32
uniq_shard_of(const RelFileLocator *loc, const SiftUniqPartId *id)
{
	uint64		h1 = ((uint64) loc->dbOid << 32) | loc->relNumber;
	uint64		h2 = sift_fold64(id->gen, ((uint64) id->blk << 32) | id->xmin);

	return (uint32) (sift_fmix64(sift_fold64(h1, h2)) & (UNIQ_PERSIST_SHARDS - 1));
}

static void
uniq_pool_init(SIFT_DSM_INIT_ARGS)
{
	UniqBloomPool *u = (UniqBloomPool *) ptr;

	memset(u, 0, sizeof(*u));
	u->tranche = sift_tranche_new(UNIQ_PERSIST_TRANCHE);
	pg_atomic_init_u64(&u->clock, 0);
	pg_atomic_init_u64(&u->stores, 0);
	pg_atomic_init_u64(&u->hits, 0);
	for (int s = 0; s < UNIQ_PERSIST_SHARDS; s++)
	{
		LWLockInitialize(&u->shard[s].lock.lock, u->tranche);
		for (int w = 0; w < UNIQ_PERSIST_WAYS; w++)
			pg_atomic_init_u64(&u->shard[s].slots[w].tick, 0);
	}
}

static UniqBloomPool *
uniq_pool_get(void)
{
	/* Accounted in SIFT_SHM_MANIFEST fixed bytes: skip when shared_cache_kb is too small to hold the 4 MB segment cleanly */
	if (sift_shm_limit_bytes() < sizeof(UniqBloomPool) * 4)
		return NULL;
	if (pool_ptr == NULL)
	{
		/* MEM[MEM-SHM-26]: DSM sharded UNIQUE Bloom cache sift_uniq_bloom_1 (4 MB fixed, accounted in SIFT_SHM_MANIFEST) */
		pool_ptr = sift_dsm_try(UNIQ_PERSIST_DSM_NAME, sizeof(UniqBloomPool), uniq_pool_init);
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
	UniqBloomShard *sh;
	Size		bytes = 0;
	uint32		m = 0,
				nt = 0;
	uint64	   *copy = NULL;

	if (u == NULL)
		return false;
	sh = &u->shard[uniq_shard_of(loc, id)];
	LWLockAcquire(&sh->lock.lock, LW_SHARED);
	for (int i = 0; i < UNIQ_PERSIST_WAYS; i++)
	{
		UniqBloomSlot *s = &sh->slots[i];

		if (slot_matches(s, loc, id))
		{
			bytes = ((Size) s->mask + 1) / 8;
			m = s->mask;
			nt = s->ntags;
			pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
			break;
		}
	}
	LWLockRelease(&sh->lock.lock);
	if (bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES || !sift_cache_room(bytes))
		return false;
	copy = MemoryContextAlloc(cx, bytes);
	LWLockAcquire(&sh->lock.lock, LW_SHARED);
	for (int i = 0; i < UNIQ_PERSIST_WAYS; i++)
	{
		UniqBloomSlot *s = &sh->slots[i];

		if (slot_matches(s, loc, id) && ((Size) s->mask + 1) / 8 == bytes)
		{
			memcpy(copy, s->words, bytes);
			pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
			pg_atomic_fetch_add_u64(&u->hits, 1);
			LWLockRelease(&sh->lock.lock);
			*bloom = copy;
			*mask = m;
			*ntags = nt;
			return true;
		}
	}
	LWLockRelease(&sh->lock.lock);
	pfree(copy);
	return false;
}

void
sift_uniq_persist_store(const RelFileLocator *loc, const SiftUniqPartId *id, const uint64 *bloom, uint32 mask, uint32 ntags)
{
	UniqBloomPool *u = uniq_pool_get();
	UniqBloomShard *sh;
	Size		bytes = ((Size) mask + 1) / 8;
	int			victim = -1;
	uint64		oldest = UINT64_MAX;

	if (u == NULL || bloom == NULL || bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES)
		return;
	sh = &u->shard[uniq_shard_of(loc, id)];
	LWLockAcquire(&sh->lock.lock, LW_EXCLUSIVE);
	for (int i = 0; i < UNIQ_PERSIST_WAYS; i++)
	{
		UniqBloomSlot *s = &sh->slots[i];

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
		UniqBloomSlot *s = &sh->slots[victim];

		s->in_use = true;
		s->loc = *loc;
		s->id = *id;
		s->mask = mask;
		s->ntags = ntags;
		pg_atomic_write_u64(&s->tick, pg_atomic_fetch_add_u64(&u->clock, 1) + 1);
		memcpy(s->words, bloom, bytes);
		pg_atomic_fetch_add_u64(&u->stores, 1);
	}
	LWLockRelease(&sh->lock.lock);
}

#ifdef SIFT_TESTING
void
sift_uniq_persist_stats(uint64 *stores, uint64 *hits)
{
	UniqBloomPool *u = uniq_pool_get();

	*stores = u != NULL ? pg_atomic_read_u64(&u->stores) : 0;
	*hits = u != NULL ? pg_atomic_read_u64(&u->hits) : 0;
}
#endif
