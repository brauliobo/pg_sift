#ifndef SIFT_CORE_SHM_LEASE_RETIRED_H
#define SIFT_CORE_SHM_LEASE_RETIRED_H

#include "postgres.h"

#include "lib/dshash.h"

#include "core/shm/lease.h"

typedef struct SiftRetiredPool
{
	RelFileLocator locator;
	int			n;
	BlockNumber pages[SIFT_LEASE_PAGES];
} SiftRetiredPool;

typedef struct SiftRetiredPools
{
	dshash_table_handle handle;
	pg_atomic_uint32 count;
	char		arena[128 * 1024] pg_attribute_aligned(PG_CACHE_LINE_SIZE);
} SiftRetiredPools;

extern void sift_retired_pool_init(SiftRetiredPools *pools, int tranche);
extern SiftRetiredPool *sift_retired_pool_reserve(SiftRetiredPools *pools, const RelFileLocator *loc);
extern void sift_retired_pool_publish(SiftRetiredPool *entry);
extern int sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages);
extern void sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc);
extern void sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db);

#endif
