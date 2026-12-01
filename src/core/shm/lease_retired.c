#include "postgres.h"

#include "common/hashfn.h"

#include "core/shm/lease_retired.h"

static uint32
retired_hash(const RelFileLocator *loc)
{
	return hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator));
}

void
sift_retired_pool_init(SiftRetiredPools *pools, int tranche)
{
	LWLockInitialize(&pools->lock, tranche);
	pg_atomic_init_u32(&pools->count, 0);
	pools->seq = 0;
	for (int i = 0; i < SIFT_RETIRED_SLOTS; i++)
		pools->slot[i].n = -1;
}

bool
sift_retired_pool_put(SiftRetiredPools *pools, const RelFileLocator *loc, const BlockNumber *pages, int n, RelFileLocator *discarded)
{
	uint32		h = retired_hash(loc);
	SiftRetiredPool *same = NULL,
			   *empty = NULL,
			   *zero = NULL;
	bool		has_discarded = false;

	Assert(n >= 0 && n <= SIFT_LEASE_PAGES);
	LWLockAcquire(&pools->lock, LW_EXCLUSIVE);
	for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
	{
		SiftRetiredPool *s = &pools->slot[(h + p) & (SIFT_RETIRED_SLOTS - 1)];

		if (s->n < 0)
		{
			if (empty == NULL)
				empty = s;
			continue;
		}
		if (RelFileLocatorEquals(s->locator, *loc))
		{
			same = s;
			break;
		}
		if (s->n == 0 && (zero == NULL || (int32) (s->stamp - zero->stamp) < 0))
			zero = s;
	}
	if (same != NULL)
	{
		int			keep = Min(n, SIFT_LEASE_PAGES - same->n);

		if (keep > 0)
			memcpy(same->pages + same->n, pages, keep * sizeof(BlockNumber));
		same->n += keep;
		same->stamp = ++pools->seq;
		if (keep < n)
		{
			*discarded = *loc;
			has_discarded = true;
		}
	}
	else if (empty != NULL)
	{
		empty->locator = *loc;
		empty->n = n;
		empty->stamp = ++pools->seq;
		if (n > 0)
			memcpy(empty->pages, pages, n * sizeof(BlockNumber));
		pg_atomic_fetch_add_u32(&pools->count, 1);
	}
	else if (zero != NULL)
	{
		*discarded = zero->locator;
		has_discarded = true;
		zero->locator = *loc;
		zero->n = n;
		zero->stamp = ++pools->seq;
		if (n > 0)
			memcpy(zero->pages, pages, n * sizeof(BlockNumber));
	}
	else
	{
		*discarded = *loc;
		has_discarded = true;
	}
	LWLockRelease(&pools->lock);
	return has_discarded;
}

int
sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages)
{
	uint32		h;
	int			n = -1;

	if (pg_atomic_read_u32(&pools->count) == 0)
		return -1;
	h = retired_hash(loc);
	LWLockAcquire(&pools->lock, LW_EXCLUSIVE);
	for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
	{
		SiftRetiredPool *s = &pools->slot[(h + p) & (SIFT_RETIRED_SLOTS - 1)];

		if (s->n >= 0 && RelFileLocatorEquals(s->locator, *loc))
		{
			n = s->n;
			if (n > 0)
				memcpy(pages, s->pages, n * sizeof(BlockNumber));
			s->n = -1;
			pg_atomic_fetch_sub_u32(&pools->count, 1);
			break;
		}
	}
	LWLockRelease(&pools->lock);
	return n;
}

void
sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc)
{
	uint32		h;

	if (pg_atomic_read_u32(&pools->count) == 0)
		return;
	h = retired_hash(loc);
	LWLockAcquire(&pools->lock, LW_EXCLUSIVE);
	for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
	{
		SiftRetiredPool *s = &pools->slot[(h + p) & (SIFT_RETIRED_SLOTS - 1)];

		if (s->n >= 0 && RelFileLocatorEquals(s->locator, *loc))
		{
			s->n = -1;
			pg_atomic_fetch_sub_u32(&pools->count, 1);
			break;
		}
	}
	LWLockRelease(&pools->lock);
}

void
sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db)
{
	if (pg_atomic_read_u32(&pools->count) == 0)
		return;
	LWLockAcquire(&pools->lock, LW_EXCLUSIVE);
	for (int i = 0; i < SIFT_RETIRED_SLOTS; i++)
		if (pools->slot[i].n >= 0 && pools->slot[i].locator.dbOid == db)
		{
			pools->slot[i].n = -1;
			pg_atomic_fetch_sub_u32(&pools->count, 1);
		}
	LWLockRelease(&pools->lock);
}
