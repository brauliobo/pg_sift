#ifndef SIFT_CORE_SHM_LEASE_RETIRED_H
#define SIFT_CORE_SHM_LEASE_RETIRED_H

#include "postgres.h"

#include "port/atomics.h"
#include "storage/lwlock.h"

#include "core/shm/lease.h"

#define SIFT_RETIRED_SLOTS		1024
#define SIFT_RETIRED_PROBES		32

typedef struct SiftRetiredPool
{
	RelFileLocator locator;
	int			n;				/* -1: empty, 0..SIFT_LEASE_PAGES: live */
	uint32		stamp;
	BlockNumber pages[SIFT_LEASE_PAGES];
} SiftRetiredPool;

typedef struct SiftRetiredPools
{
	LWLock		lock;
	pg_atomic_uint32 count;
	uint32		seq;
	SiftRetiredPool slot[SIFT_RETIRED_SLOTS];
} SiftRetiredPools;

extern void sift_retired_pool_init(SiftRetiredPools *pools, int tranche);
extern bool sift_retired_pool_put(SiftRetiredPools *pools, const RelFileLocator *loc, const BlockNumber *pages, int n, RelFileLocator *discarded);
extern int	sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages);
extern void sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc);
extern void sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db);

#endif
