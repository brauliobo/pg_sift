#ifndef SIFT_CORE_SHM_LEASE_RETIRED_H
#define SIFT_CORE_SHM_LEASE_RETIRED_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/lwlock.h"

#include "core/shm/lease.h"
#ifndef SIFT_S49_STANDALONE
#include "core/shm/dhash.h"
#endif

#define SIFT_RETIRED_SLOTS		1024
#define SIFT_RETIRED_SHARDS		16
#define SIFT_RETIRED_PER_SHARD	(SIFT_RETIRED_SLOTS / SIFT_RETIRED_SHARDS)
#define SIFT_RETIRED_PROBES		32

StaticAssertDecl(SIFT_RETIRED_SLOTS == SIFT_RETIRED_SHARDS * SIFT_RETIRED_PER_SHARD,
				 "retired slots divide evenly into shards");

typedef struct SiftRetiredPool
{
	RelFileLocator locator;
	int			n;				/* -1: empty, 0..SIFT_LEASE_PAGES: live */
	uint32		stamp;
	BlockNumber pages[SIFT_LEASE_PAGES];
} SiftRetiredPool;

typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRetiredShard
{
	LWLock		lock;
	uint32		seq;
} SiftRetiredShard;

typedef struct SiftRetiredPools
{
	SiftRetiredShard shard[SIFT_RETIRED_SHARDS];
	pg_atomic_uint32 count;
	pg_atomic_uint32 overflow_count;
#ifndef SIFT_S49_STANDALONE
	SiftShmDHashCtrl overflow;
#endif
	SiftRetiredPool slot[SIFT_RETIRED_SLOTS];
} SiftRetiredPools;

extern void sift_retired_pool_init(SiftRetiredPools *pools, int tranche);
extern bool sift_retired_pool_put(SiftRetiredPools *pools, const RelFileLocator *loc, const BlockNumber *pages, int n, RelFileLocator *discarded);
extern int	sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages);
extern void sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc);
extern void sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db);

#endif
