#include "postgres.h"

#include "common/hashfn.h"

#include "core/hash.h"
#include "core/shm/lease_retired.h"

static inline uint32
retired_hash(const RelFileLocator *loc)
{
	return hash_bytes((const unsigned char *) loc, sizeof(RelFileLocator));
}

static inline uint32
retired_shard_of(uint32 h)
{
	return h & (SIFT_RETIRED_SHARDS - 1);
}

static inline SiftRetiredPool *
retired_slot_at(SiftRetiredPools *pools, uint32 h, int p)
{
	uint32		sh = retired_shard_of(h);
	uint32		off = ((h >> 4) + (uint32) p) & (SIFT_RETIRED_PER_SHARD - 1);

	return &pools->slot[sh * SIFT_RETIRED_PER_SHARD + off];
}

#ifndef SIFT_S49_STANDALONE
typedef struct RetiredOverflowVal
{
	int			n;
	BlockNumber pages[SIFT_LEASE_PAGES];
} RetiredOverflowVal;

static SiftShmDHashLocal retired_ovf_loc;

static inline uint64
retired_hash64(const RelFileLocator *loc)
{
	uint64		k = ((uint64) loc->dbOid << 32) | loc->spcOid;

	return sift_fmix64(sift_fold64(k, loc->relNumber));
}

static bool
retired_ovf_attach(SiftRetiredPools *pools, bool create)
{
	if (retired_ovf_loc.area != NULL && retired_ovf_loc.ctrl == &pools->overflow)
		return true;
	return sift_shm_dhash_attach(&retired_ovf_loc, &pools->overflow, create, "sift cache retired overflow");
}

typedef struct RetiredOvfPutCtx
{
	SiftRetiredPools *pools;
	const BlockNumber *pages;
	int			n;
	bool		discarded_self;
} RetiredOvfPutCtx;

static void
retired_ovf_put_cb(void *val, bool created, void *arg)
{
	RetiredOverflowVal *v = val;
	RetiredOvfPutCtx *ctx = arg;

	if (created)
	{
		v->n = ctx->n;
		if (ctx->n > 0)
			memcpy(v->pages, ctx->pages, (Size) ctx->n * sizeof(BlockNumber));
		pg_atomic_fetch_add_u32(&ctx->pools->overflow_count, 1);
	}
	else
	{
		int			keep = Min(ctx->n, SIFT_LEASE_PAGES - v->n);

		if (keep > 0)
			memcpy(v->pages + v->n, ctx->pages, (Size) keep * sizeof(BlockNumber));
		v->n += keep;
		if (keep < ctx->n)
			ctx->discarded_self = true;
	}
}

static bool
retired_ovf_put(SiftRetiredPools *pools, const RelFileLocator *loc, const BlockNumber *pages, int n, bool *discarded_self)
{
	uint64		h64 = retired_hash64(loc);
	RetiredOvfPutCtx ctx = {.pools = pools,.pages = pages,.n = n,.discarded_self = false};

	*discarded_self = false;
	if (!retired_ovf_attach(pools, true))
		return false;
	if (!sift_shm_dhash_mutate(&retired_ovf_loc, loc, h64, true, retired_ovf_put_cb, &ctx, NULL))
		return false;
	*discarded_self = ctx.discarded_self;
	return true;
}

static int
retired_ovf_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages)
{
	uint64		h64;
	RetiredOverflowVal v;

	if (pg_atomic_read_u32(&pools->overflow_count) == 0 || !retired_ovf_attach(pools, false))
		return -1;
	h64 = retired_hash64(loc);
	if (!sift_shm_dhash_take(&retired_ovf_loc, loc, h64, &v))
		return -1;
	pg_atomic_fetch_sub_u32(&pools->overflow_count, 1);
	if (v.n > 0)
		memcpy(pages, v.pages, (Size) v.n * sizeof(BlockNumber));
	return v.n;
}

static void
retired_ovf_forget(SiftRetiredPools *pools, const RelFileLocator *loc)
{
	if (pg_atomic_read_u32(&pools->overflow_count) == 0 || !retired_ovf_attach(pools, false))
		return;
	if (sift_shm_dhash_delete(&retired_ovf_loc, loc, retired_hash64(loc)))
		pg_atomic_fetch_sub_u32(&pools->overflow_count, 1);
}

static bool
retired_ovf_match_db(const void *key, const void *val pg_attribute_unused(), void *arg)
{
	return ((const RelFileLocator *) key)->dbOid == *(const Oid *) arg;
}

static void
retired_ovf_forget_db(SiftRetiredPools *pools, Oid db)
{
	uint64		removed;

	if (pg_atomic_read_u32(&pools->overflow_count) == 0 || !retired_ovf_attach(pools, false))
		return;
	removed = sift_shm_dhash_delete_if(&retired_ovf_loc, retired_ovf_match_db, &db);
	if (removed > 0)
		pg_atomic_fetch_sub_u32(&pools->overflow_count, (uint32) removed);
}
#endif

void
sift_retired_pool_init(SiftRetiredPools *pools, int tranche)
{
	for (int s = 0; s < SIFT_RETIRED_SHARDS; s++)
	{
		LWLockInitialize(&pools->shard[s].lock, tranche);
		pools->shard[s].seq = 0;
	}
	pg_atomic_init_u32(&pools->count, 0);
	pg_atomic_init_u32(&pools->overflow_count, 0);
#ifndef SIFT_S49_STANDALONE
	sift_shm_dhash_ctrl_init(&pools->overflow, tranche, sizeof(RelFileLocator), sizeof(RetiredOverflowVal));
#endif
	for (int i = 0; i < SIFT_RETIRED_SLOTS; i++)
		pools->slot[i].n = -1;
}

bool
sift_retired_pool_put(SiftRetiredPools *pools, const RelFileLocator *loc, const BlockNumber *pages, int n, RelFileLocator *discarded)
{
	uint32		h = retired_hash(loc);
	uint32		sh = retired_shard_of(h);
	SiftRetiredShard *shard = &pools->shard[sh];
	SiftRetiredPool *same = NULL,
			   *empty = NULL,
			   *zero = NULL;
	bool		has_discarded = false;
	bool		need_overflow = false;

	Assert(n >= 0 && n <= SIFT_LEASE_PAGES);
	LWLockAcquire(&shard->lock, LW_EXCLUSIVE);
	for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
	{
		SiftRetiredPool *s = retired_slot_at(pools, h, p);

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
		same->stamp = ++shard->seq;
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
		empty->stamp = ++shard->seq;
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
		zero->stamp = ++shard->seq;
		if (n > 0)
			memcpy(zero->pages, pages, n * sizeof(BlockNumber));
	}
	else
		need_overflow = true;
	LWLockRelease(&shard->lock);

	if (need_overflow)
	{
#ifndef SIFT_S49_STANDALONE
		bool		discarded_self = false;

		if (retired_ovf_put(pools, loc, pages, n, &discarded_self))
		{
			if (discarded_self)
			{
				*discarded = *loc;
				has_discarded = true;
			}
			return has_discarded;
		}
#endif
		*discarded = *loc;
		has_discarded = true;
	}
	return has_discarded;
}

int
sift_retired_pool_take(SiftRetiredPools *pools, const RelFileLocator *loc, BlockNumber *pages)
{
	uint32		h;
	uint32		sh;
	int			n = -1;

	if (pg_atomic_read_u32(&pools->count) > 0)
	{
		h = retired_hash(loc);
		sh = retired_shard_of(h);
		LWLockAcquire(&pools->shard[sh].lock, LW_EXCLUSIVE);
		for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
		{
			SiftRetiredPool *s = retired_slot_at(pools, h, p);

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
		LWLockRelease(&pools->shard[sh].lock);
		if (n >= 0)
		{
#ifndef SIFT_S49_STANDALONE
			if (pg_atomic_read_u32(&pools->overflow_count) > 0)
			{
				BlockNumber ovf[SIFT_LEASE_PAGES];
				int			ovf_n = retired_ovf_take(pools, loc, ovf);

				if (ovf_n > 0)
				{
					int			take = Min(ovf_n, SIFT_LEASE_PAGES - n);

					if (take > 0)
					{
						memcpy(pages + n, ovf, (Size) take * sizeof(BlockNumber));
						n += take;
					}
					if (take < ovf_n)
					{
						bool		discarded_self = false;

						(void) retired_ovf_put(pools, loc, ovf + take, ovf_n - take, &discarded_self);
					}
				}
			}
#endif
			return n;
		}
	}
#ifndef SIFT_S49_STANDALONE
	return retired_ovf_take(pools, loc, pages);
#else
	return -1;
#endif
}

void
sift_retired_pool_forget(SiftRetiredPools *pools, const RelFileLocator *loc)
{
	if (pg_atomic_read_u32(&pools->count) > 0)
	{
		uint32		h = retired_hash(loc);
		uint32		sh = retired_shard_of(h);

		LWLockAcquire(&pools->shard[sh].lock, LW_EXCLUSIVE);
		for (int p = 0; p < SIFT_RETIRED_PROBES; p++)
		{
			SiftRetiredPool *s = retired_slot_at(pools, h, p);

			if (s->n >= 0 && RelFileLocatorEquals(s->locator, *loc))
			{
				s->n = -1;
				pg_atomic_fetch_sub_u32(&pools->count, 1);
				break;
			}
		}
		LWLockRelease(&pools->shard[sh].lock);
	}
#ifndef SIFT_S49_STANDALONE
	retired_ovf_forget(pools, loc);
#endif
}

void
sift_retired_pool_forget_db(SiftRetiredPools *pools, Oid db)
{
	if (pg_atomic_read_u32(&pools->count) > 0)
	{
		for (int sh = 0; sh < SIFT_RETIRED_SHARDS; sh++)
		{
			int			base = sh * SIFT_RETIRED_PER_SHARD;

			LWLockAcquire(&pools->shard[sh].lock, LW_EXCLUSIVE);
			for (int i = base; i < base + SIFT_RETIRED_PER_SHARD; i++)
				if (pools->slot[i].n >= 0 && pools->slot[i].locator.dbOid == db)
				{
					pools->slot[i].n = -1;
					pg_atomic_fetch_sub_u32(&pools->count, 1);
				}
			LWLockRelease(&pools->shard[sh].lock);
		}
	}
#ifndef SIFT_S49_STANDALONE
	retired_ovf_forget_db(pools, db);
#endif
}
