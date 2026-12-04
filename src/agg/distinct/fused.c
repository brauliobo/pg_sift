/*
 * agg/distinct/fused.c - SiftFusedDistinct implementation (agg/distinct/fused.h).
 */
#include "postgres.h"

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "agg/distinct/fused.h"

#define FUSED_FIRST_CAP		64
#define FUSED_TILE			256
#define FUSED_AHEAD			32
#define FUSED_BUCKET_BITS	6
#define FUSED_BUCKETS		(1 << FUSED_BUCKET_BITS)
#define FUSED_RADIX_CAP		(UINT64CONST(1) << 16)
#define FUSED_DEDUP_SHIFT	1
#define FUSED_BUCKET_FIRST	256

typedef struct SiftFusedEntry
{
	uint64		val;
	uint64		mask;
	uint32		gid1;			/* gid + 1; 0 = empty slot */
	uint32		h32;
} SiftFusedEntry;

typedef struct FusedBucket
{
	SiftFusedEntry *p;
	uint32		n;
	uint32		cap;
} FusedBucket;

struct SiftFusedDistinct
{
	MemoryContext cx;
	uint64		budget;
	SiftFusedEntry *tab;
	uint64		cap;
	uint64		count;
	uint64		radix_cap;
	FusedBucket *bk;
	uint64		kept;
	uint64		fresh;
	uint64		bk_bytes;
	SiftFusedEntry *scratch;
	uint64		scratch_cap;
};

uint64
sift_fused_bytes(const SiftFusedDistinct *f)
{
	const uint64 scratch = f->scratch_cap * sizeof(SiftFusedEntry);

	if (f->bk != NULL)
		return scratch + f->bk_bytes;
	return f->cap * sizeof(SiftFusedEntry);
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
	return sift_fused_create_ex(cx, budget_bytes, FUSED_RADIX_CAP);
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

	if (sift_fused_bytes(f) + ocap * 2 * sizeof(SiftFusedEntry) > f->budget)
		return false;
	f->cap = ocap * 2;
	f->tab = MemoryContextAllocExtended(f->cx, f->cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
	rehash(f->tab, f->cap, old, ocap);
	pfree(old);
	return true;
}

static inline FusedBucket *
bucket_of(const SiftFusedDistinct *f, uint64 h)
{
	return &f->bk[h >> (64 - FUSED_BUCKET_BITS)];
}

static inline void
bucket_push(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask, uint64 h)
{
	FusedBucket *b = bucket_of(f, h);

	if (b->n == b->cap)
	{
		const uint32 cap = Max(FUSED_BUCKET_FIRST, b->cap * 2);

		b->p = b->p == NULL ? MemoryContextAllocExtended(f->cx, (Size) cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE) :
			repalloc_extended(b->p, (Size) cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE);
		f->bk_bytes += (uint64) (cap - b->cap) * sizeof(SiftFusedEntry);
		b->cap = cap;
	}
	b->p[b->n++] = (SiftFusedEntry) {.val = val, .mask = mask, .gid1 = gid + 1, .h32 = (uint32) h};
}

static uint32
dedup_bucket_entries(SiftFusedEntry *tab, uint64 cap, SiftFusedEntry *p, uint32 n)
{
	const uint64 mask = cap - 1;
	uint32		out = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftFusedEntry e = p[i];

		if (i + FUSED_AHEAD < n)
			__builtin_prefetch(&tab[p[i + FUSED_AHEAD].h32 & mask], 1);
		for (uint64 j = e.h32 & mask;; j = (j + 1) & mask)
		{
			if (tab[j].gid1 == 0)
			{
				tab[j] = e;
				break;
			}
			if (tab[j].val == e.val && tab[j].gid1 == e.gid1)
			{
				tab[j].mask |= e.mask;
				break;
			}
		}
	}
	for (uint64 j = 0; j < cap; j++)
		if (tab[j].gid1 != 0)
			p[out++] = tab[j];
	return out;
}

static bool
bucket_dedup(SiftFusedDistinct *f, FusedBucket *b)
{
	const uint64 cap = pg_nextpower2_64(Max(64, (uint64) b->n * 2));

	if (b->n == 0)
		return true;
	if (cap > f->scratch_cap)
	{
		if (sift_fused_bytes(f) + (cap - f->scratch_cap) * sizeof(SiftFusedEntry) > f->budget)
			return false;
		if (f->scratch != NULL)
			pfree(f->scratch);
		f->scratch = MemoryContextAllocExtended(f->cx, cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE);
		f->scratch_cap = cap;
	}
	memset(f->scratch, 0, cap * sizeof(SiftFusedEntry));
	b->n = dedup_bucket_entries(f->scratch, cap, b->p, b->n);
	return true;
}

static bool
buckets_dedup(SiftFusedDistinct *f)
{
	uint64		kept = 0;

	for (int i = 0; i < FUSED_BUCKETS; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (!bucket_dedup(f, &f->bk[i]))
			return false;
		kept += f->bk[i].n;
	}
	f->kept = kept;
	f->fresh = 0;
	return true;
}

static bool
bucket_put(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask, uint64 h)
{
	FusedBucket *b = bucket_of(f, h);
	uint64		grow;

	if (f->fresh >= Max(f->radix_cap << FUSED_DEDUP_SHIFT, f->kept) && !buckets_dedup(f))
		return false;
	grow = b->n == b->cap ? (uint64) (Max(FUSED_BUCKET_FIRST, b->cap * 2) - b->cap) * sizeof(SiftFusedEntry) : 0;
	if (grow > 0 && sift_fused_bytes(f) + grow > f->budget)
	{
		if (!bucket_dedup(f, b))
			return false;
		if (b->n > b->cap - b->cap / 4)
			return false;
	}
	bucket_push(f, gid, val, mask, h);
	f->fresh++;
	return true;
}

static bool
to_buckets(SiftFusedDistinct *f)
{
	SiftFusedEntry *old = f->tab;
	const uint64 first = Min(f->count, (uint64) FUSED_BUCKETS) * FUSED_BUCKET_FIRST;

	if (sift_fused_bytes(f) + FUSED_BUCKETS * sizeof(FusedBucket) + (f->count * 2 + first) * sizeof(SiftFusedEntry) > f->budget)
		return false;
	f->bk = MemoryContextAllocZero(f->cx, FUSED_BUCKETS * sizeof(FusedBucket));
	f->bk_bytes = FUSED_BUCKETS * sizeof(FusedBucket);
	for (uint64 i = 0; i < f->cap; i++)
		if (old[i].gid1 != 0)
			bucket_push(f, old[i].gid1 - 1, old[i].val, old[i].mask, sift_du64_pair_hash(old[i].val, old[i].gid1 - 1));
	f->kept = f->count;
	pfree(old);
	f->tab = NULL;
	f->cap = 0;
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
			return to_buckets(f) && bucket_put(f, gid, val, mask, h);
		if (!table_grow(f))
			return false;
		i = empty_slot(f, h);
	}
	f->tab[i] = (SiftFusedEntry) {.val = val, .mask = mask, .gid1 = gid + 1};
	f->count++;
	return true;
}

static inline bool
put_one(SiftFusedDistinct *f, uint32 gid, uint64 val, uint64 mask, uint64 h)
{
	return f->bk != NULL ? bucket_put(f, gid, val, mask, h) : table_put(f, gid, val, mask, h);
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
	if (f->bk == NULL)
	{
		for (uint64 i = 0; i < f->cap; i++)
			if (f->tab[i].gid1 != 0)
				fn(arg, f->tab[i].gid1 - 1, f->tab[i].val, f->tab[i].mask);
		return;
	}
	for (int i = 0; i < FUSED_BUCKETS; i++)
	{
		FusedBucket *b = &f->bk[i];

		CHECK_FOR_INTERRUPTS();
		if (b->n == 0)
			continue;
		if (b->n > 1)
		{
			const uint64 cap = pg_nextpower2_64(Max(64, (uint64) b->n * 2));
			SiftFusedEntry *tab;

			if (cap <= f->scratch_cap)
				tab = f->scratch;
			else
				tab = MemoryContextAllocExtended(f->cx, cap * sizeof(SiftFusedEntry), MCXT_ALLOC_HUGE);
			memset(tab, 0, cap * sizeof(SiftFusedEntry));
			b->n = dedup_bucket_entries(tab, cap, b->p, b->n);
			if (tab != f->scratch)
				pfree(tab);
		}
		for (uint32 k = 0; k < b->n; k++)
			fn(arg, b->p[k].gid1 - 1, b->p[k].val, b->p[k].mask);
	}
}

void
sift_fused_free(SiftFusedDistinct *f)
{
	for (int i = 0; f->bk != NULL && i < FUSED_BUCKETS; i++)
		if (f->bk[i].p != NULL)
			pfree(f->bk[i].p);
	if (f->bk != NULL)
		pfree(f->bk);
	if (f->tab != NULL)
		pfree(f->tab);
	if (f->scratch != NULL)
		pfree(f->scratch);
	pfree(f);
}
