/*
 * agg/distinct/fused.c - SiftFusedDistinct implementation (agg/distinct/fused.h).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/distinct/fused.h"
#include "core/limits.h"

#define FUSED_FIRST_CAP		64
#define FUSED_TILE			256
#define FUSED_AHEAD			32
#define FUSED_RADIX_CAP		(UINT64CONST(1) << 16)

typedef struct SiftFusedEntry
{
	uint64		val;
	uint64		mask;
	uint32		gid1;			/* gid + 1; 0 = empty slot */
	uint32		h32;
} SiftFusedEntry;

typedef SiftFusedEntry DuPair;
#define DU_SET SiftFusedDistinct
#define DU_MASKED
#include "agg/distinct/buckets.h"

uint64
sift_fused_bytes(const SiftFusedDistinct *f)
{
	return bucket_bytes(f);
}

SiftFusedDistinct *
sift_fused_create_ex(MemoryContext cx, uint64 budget_bytes, uint64 radix_cap)
{
	SiftFusedDistinct *f = MemoryContextAllocZero(cx, sizeof(SiftFusedDistinct));

	f->cx = cx;
	f->budget = budget_bytes;
	f->radix_cap = radix_cap;
	f->cap = FUSED_FIRST_CAP;
	f->tab = MemoryContextAllocExtended(cx, f->cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	return f;
}

SiftFusedDistinct *
sift_fused_create(MemoryContext cx, uint64 budget_bytes)
{
	return sift_fused_create_ex(cx, budget_bytes, sift_limit(dist_fused_radix, FUSED_RADIX_CAP));
}

void
sift_fused_set_budget(SiftFusedDistinct *f, uint64 budget_bytes)
{
	f->budget = budget_bytes;
}

static inline uint64
empty_slot(const SiftFusedDistinct *f, uint64 h)
{
	uint64		i = h & (f->cap - 1);

	while (f->tab[i].gid1 != 0)
		i = (i + 1) & (f->cap - 1);
	return i;
}

static void
rehash(SiftFusedEntry *dst, uint64 dcap, const SiftFusedEntry *src, uint64 scap)
{
	const uint64 mask = dcap - 1;

	for (uint64 i = 0; i < scap; i++)
	{
		uint64		j;

		if (i + FUSED_AHEAD < scap && src[i + FUSED_AHEAD].gid1 != 0)
			__builtin_prefetch(&dst[sift_du64_pair_hash(src[i + FUSED_AHEAD].val, src[i + FUSED_AHEAD].gid1 - 1) & mask], 1);
		if (src[i].gid1 == 0)
			continue;
		for (j = sift_du64_pair_hash(src[i].val, src[i].gid1 - 1) & mask; dst[j].gid1 != 0; j = (j + 1) & mask)
			;
		dst[j] = src[i];
	}
}

static bool
table_grow(SiftFusedDistinct *f)
{
	SiftFusedEntry *old = f->tab;
	const uint64 ocap = f->cap;

	if (!bucket_admit(f, sift_fused_bytes(f) + ocap * 2 * sizeof(SiftFusedEntry)))
		return false;
	f->cap = ocap * 2;
	f->tab = MemoryContextAllocExtended(f->cx, f->cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	rehash(f->tab, f->cap, old, ocap);
	pfree(old);
	return true;
}

static bool
table_put(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask, uint64 h)
{
	uint64		i;

	for (i = h & (f->cap - 1); f->tab[i].gid1 != 0; i = (i + 1) & (f->cap - 1))
		if (f->tab[i].val == val && f->tab[i].gid1 == gid + 1)
		{
			f->tab[i].mask |= mask;
			return true;
		}
	if ((f->count + 1) * 10 > f->cap * 7)
	{
		if (f->cap >= f->radix_cap)
			return to_buckets(f) && bucket_put(f, (DuPair) {.val = val, .mask = mask, .gid1 = gid + 1}, h);
		if (!table_grow(f))
			return false;
		i = empty_slot(f, h);
	}
	f->tab[i] = (SiftFusedEntry) {.val = val, .mask = mask, .gid1 = gid + 1, .h32 = du_pack_h32(h)};
	f->count++;
	return true;
}

static inline bool
put_one(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask, uint64 h)
{
	bool		accepted = f->bk != NULL ? bucket_put(f, (DuPair) {.val = val, .mask = mask, .gid1 = gid + 1}, h) : table_put(f, gid, val, mask, h);

	DU_STAT(sift_du_stats.accepted += accepted);
	return accepted;
}

bool
sift_fused_add(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask)
{
	return mask == 0 || put_one(f, gid, val, mask, sift_du64_pair_hash(val, gid));
}

uint32
sift_fused_add_batch(SiftFusedDistinct *f, const uint32 *gids, const uint64 *vals, const uint64 *masks, uint32 n)
{
	uint64		h[FUSED_TILE];

	for (uint32 base = 0; base < n; base += FUSED_TILE)
	{
		const uint32 m = Min(FUSED_TILE, n - base);

		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < m; i++)
			h[i] = sift_du64_pair_hash(vals[base + i], gids[base + i]);
		for (uint32 i = 0; f->bk == NULL && i < Min(m, FUSED_AHEAD); i++)
			__builtin_prefetch(&f->tab[h[i] & (f->cap - 1)], 1);
		for (uint32 i = 0; i < m; i++)
		{
			if (f->bk == NULL && i + FUSED_AHEAD < m)
				__builtin_prefetch(&f->tab[h[i + FUSED_AHEAD] & (f->cap - 1)], 1);
			if (masks[base + i] != 0 && !put_one(f, gids[base + i], vals[base + i], masks[base + i], h[i]))
				return base + i;
		}
	}
	return n;
}

void
sift_fused_each(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, fused_each_visits, count));
	if (f->bk == NULL)
	{
		for (uint64 i = 0; i < f->cap; i++)
			if (f->tab[i].gid1 != 0)
				fn(arg, f->tab[i].gid1 - 1, f->tab[i].val, f->tab[i].mask);
		return;
	}
	DU_STAT(sift_du_stats.fused++);
	buckets_reduce(f, true);
	for (int i = 0; i < DU64G_BUCKETS; i++)
	{
		DuBucket   *b = &f->bk[i];

		for (uint32 k = 0; k < b->n; k++)
			fn(arg, b->p[k].gid1 - 1, b->p[k].val, b->p[k].mask);
	}
}

void
sift_fused_drain(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	if (f->scratch != NULL)
	{
		pfree(f->scratch);
		f->scratch = NULL;
		f->scratch_cap = 0;
	}
	if (f->bk == NULL)
	{
		for (uint64 i = 0; i < f->cap; i++)
			if (f->tab[i].gid1 != 0)
				fn(arg, f->tab[i].gid1 - 1, f->tab[i].val, f->tab[i].mask);
		if (f->tab != NULL)
			pfree(f->tab);
		f->tab = NULL;
		f->cap = 0;
		f->count = 0;
		pfree(f);
		return;
	}
	for (int i = 0; i < DU64G_BUCKETS; i++)
	{
		DuBucket   *b = &f->bk[i];

		CHECK_FOR_INTERRUPTS();
		if (b->n > 1)
			bucket_ordered(b);
		for (uint32 k = 0; k < b->n; k++)
			fn(arg, b->p[k].gid1 - 1, b->p[k].val, b->p[k].mask);
		if (b->p != NULL)
		{
			pfree(b->p);
			f->bk_bytes = f->bk_bytes > (uint64) b->cap * sizeof(DuPair) ?
				f->bk_bytes - (uint64) b->cap * sizeof(DuPair) : 0;
			b->p = NULL;
		}
		b->n = 0;
		b->cap = 0;
	}
	pfree(f->bk);
	f->bk = NULL;
	f->bk_bytes = 0;
	pfree(f);
}

void
sift_fused_free(SiftFusedDistinct *f)
{
	buckets_free(f);
	pfree(f);
}
