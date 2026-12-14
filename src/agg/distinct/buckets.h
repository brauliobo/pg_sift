/* Radix storage for DuPair, specialized by fused.c and u64.c. */
#ifndef SIFT_AGG_DISTINCT_BUCKETS_H
#define SIFT_AGG_DISTINCT_BUCKETS_H

#include "miscadmin.h"
#include "core/bounds.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#define DU64G_BUCKET_BITS	6
#define DU64G_BUCKETS		(1 << DU64G_BUCKET_BITS)
#define DU64G_BUCKET_FIRST	256

typedef struct DuBucket
{
	DuPair	   *p;
	uint32		n;
	uint32		cap;
} DuBucket;

struct DU_SET
{
	MemoryContext cx;
	uint64		budget;
	DuPair	   *tab;
	uint64		cap;
	uint64		count;
	uint64		radix_cap;
	DuBucket   *bk;
	uint64		kept;
	uint64		fresh;
	uint64		bk_bytes;
	uint32	   *scratch;		/* one-based indices into the compacted bucket */
	uint64		scratch_cap;
#ifndef DU_MASKED
	uint64	   *gcount;
	uint64		gcap;
	uint32		max_gid;
#endif
};

typedef DU_SET DuSet;

static inline uint64
bucket_bytes(const DuSet *d)
{
	uint64		bytes = sizeof(*d) + d->cap * sizeof(DuPair) + d->bk_bytes + d->scratch_cap * sizeof(uint32);

#ifndef DU_MASKED
	bytes += (d->bk != NULL ? (uint64) d->max_gid + 1 : d->gcap) * sizeof(uint64);
#endif
	return bytes;
}

static inline bool
bucket_admit(const DuSet *d, uint64 bytes)
{
	if (bytes > d->budget)
		return false;
	DU_STAT(sift_du_stats.peak = Max(sift_du_stats.peak, bytes));
	return true;
}

static inline uint32
du_pack_h32(uint64 h)
{
	return (uint32) ((h >> (64 - DU64G_BUCKET_BITS)) << (32 - DU64G_BUCKET_BITS)) |
		((uint32) h & ((UINT32_C(1) << (32 - DU64G_BUCKET_BITS)) - 1));
}

static inline DuBucket *
bucket_of_h32(const DuSet *d, uint32 h32)
{
	return &d->bk[h32 >> (32 - DU64G_BUCKET_BITS)];
}

static inline DuBucket *
bucket_of(const DuSet *d, uint64 h)
{
	return &d->bk[h >> (64 - DU64G_BUCKET_BITS)];
}

static inline void
combine_pair(DuPair *dst, const DuPair *src)
{
#ifdef DU_MASKED
	dst->mask |= src->mask;
#endif
}

static int
du_pair_cmp(const void *a, const void *b)
{
	const DuPair *x = a,
			   *y = b;

	DU_STAT(sift_du_stats.comparisons++);
	if (x->gid1 != y->gid1)
		return x->gid1 < y->gid1 ? -1 : 1;
	return x->val < y->val ? -1 : x->val > y->val;
}

static void
bucket_ordered(DuBucket *b)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, bucket_ordered_visits, count));
	uint32		out = 1;

	DU_STAT(sift_du_stats.sorted++);
	DU_STAT(sift_du_stats.sort_bound += 4 * (uint64) b->n * (pg_leftmost_one_pos32(b->n) + 1));
	qsort(b->p, b->n, sizeof(DuPair), du_pair_cmp);
	for (uint32 i = 1; i < b->n; i++)
	{
		DuPair	   *prev = &b->p[out - 1];
		DuPair	   *e = &b->p[i];

		if (prev->gid1 == e->gid1 && prev->val == e->val)
			combine_pair(prev, e);
		else
			b->p[out++] = *e;
	}
	b->n = out;
}

static void
bucket_hash(DuBucket *b, uint32 *slots, uint64 cap)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, bucket_hash_visits, count));
	uint32		out = 0;

	memset(slots, 0, cap * sizeof(uint32));
	for (uint32 i = 0; i < b->n; i++)
	{
		const DuPair e = b->p[i];

		for (uint64 j = e.h32 & (cap - 1);; j = (j + 1) & (cap - 1))
		{
			DuPair	   *prev;

			DU_STAT(sift_du_stats.probes++);
			if (slots[j] == 0)
			{
				b->p[out++] = e;
				slots[j] = out;
				break;
			}
			prev = &b->p[slots[j] - 1];
			if (prev->gid1 == e.gid1 && prev->val == e.val)
			{
				combine_pair(prev, &e);
				break;
			}
		}
	}
	b->n = out;
}

static bool
bucket_dedup(DuSet *d, DuBucket *b, bool final, uint64 window)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, bucket_dedup_visits, count));
	const uint64 cap = pg_nextpower2_64(Max(64, (uint64) b->n * 2));

	DU_STAT(sift_du_stats.visits += b->n);
	if (b->n <= 1)
		return true;
	if (cap > window || (cap > d->scratch_cap &&
						 !bucket_admit(d, bucket_bytes(d) + cap * sizeof(uint32))))
	{
		if (!final)
			return false;
		bucket_ordered(b);
		return true;
	}
	if (cap > d->scratch_cap)
	{
		uint32	   *scratch = MemoryContextAllocExtended(d->cx, cap * sizeof(uint32), MCXT_ALLOC_HUGE);

		if (d->scratch != NULL)
			pfree(d->scratch);
		d->scratch = scratch;
		d->scratch_cap = cap;
		if (final)
			DU_STAT(sift_du_stats.allocated = Max(sift_du_stats.allocated, cap));
	}
	if (final)
		DU_STAT(sift_du_stats.used = Max(sift_du_stats.used, cap));
	bucket_hash(b, d->scratch, cap);
	return true;
}

static bool
buckets_reduce(DuSet *d, bool final)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, buckets_reduce_visits, count));
	const uint64 window = final ? (uint64) sift_limit(dist_final_scratch, PG_UINT32_MAX) : UINT64_MAX;
	uint64		kept = 0;

	if (final)
	{
		DU_STAT(sift_du_stats.finished++);
		DU_STAT(sift_du_stats.retained = d->scratch_cap);
	}
	for (int i = 0; i < DU64G_BUCKETS; i++)
	{
		DuBucket   *b = &d->bk[i];

		CHECK_FOR_INTERRUPTS();
		if (final)
		{
			DU_STAT(sift_du_stats.buckets += b->n > 0);
			DU_STAT(sift_du_stats.largest = Max(sift_du_stats.largest, b->n));
		}
		if (!bucket_dedup(d, b, final, window))
			return false;
		kept += b->n;
	}
	d->kept = kept;
	d->fresh = 0;
	if (final)
	{
		DU_STAT(sift_du_stats.emitted += kept);
		DU_STAT(sift_du_stats.visits += kept);
	}
	return true;
}

static bool
bucket_put(DuSet *d, DuPair e, uint64 h)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, bucket_put_visits, count));
	DuBucket   *b = bucket_of(d, h);
	uint64		counters = 0;

	if (d->fresh >= Max(d->radix_cap * 2, d->kept) && !buckets_reduce(d, false))
		return false;
#ifndef DU_MASKED
	if (e.gid1 - 1 > d->max_gid)
		counters = (uint64) (e.gid1 - 1 - d->max_gid) * sizeof(uint64);
#endif
	if (b->n == b->cap)
	{
		const uint64 cap = Max(DU64G_BUCKET_FIRST, (uint64) b->cap * 2);

		if (cap <= PG_UINT32_MAX && bucket_admit(d, bucket_bytes(d) + counters + cap * sizeof(DuPair)))
		{
			b->p = b->p == NULL ? MemoryContextAllocExtended(d->cx, cap * sizeof(DuPair), MCXT_ALLOC_HUGE) :
				repalloc_extended(b->p, cap * sizeof(DuPair), MCXT_ALLOC_HUGE);
			d->bk_bytes += (cap - b->cap) * sizeof(DuPair);
			b->cap = cap;
		}
		else if (b->cap == 0 || !bucket_dedup(d, b, false, UINT64_MAX) || b->n > b->cap - b->cap / 4)
			return false;
	}
#ifndef DU_MASKED
	if (counters > 0 && !bucket_admit(d, bucket_bytes(d) + counters))
		return false;
	d->max_gid = Max(d->max_gid, e.gid1 - 1);
#endif
	e.h32 = du_pack_h32(h);
	b->p[b->n++] = e;
	d->fresh++;
	return true;
}

static bool
to_buckets(DuSet *d)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, to_buckets_visits, count));
	const uint64 live = bucket_bytes(d);
	const uint64 directory = DU64G_BUCKETS * sizeof(DuBucket);
	uint64		bytes = directory;

	if (!bucket_admit(d, live + directory))
		return false;
	d->bk = MemoryContextAllocZero(d->cx, directory);
	for (uint64 i = 0; i < d->cap; i++)
	{
		const DuPair *e = &d->tab[i];

		if (e->gid1 != 0)
			bucket_of_h32(d, e->h32)->cap++;
	}
	for (int i = 0; i < DU64G_BUCKETS; i++)
	{
		DuBucket   *b = &d->bk[i];

		if (b->cap > 0)
		{
			b->cap = pg_nextpower2_32(Max(DU64G_BUCKET_FIRST, b->cap));
			bytes += (uint64) b->cap * sizeof(DuPair);
		}
	}
	if (!bucket_admit(d, live + bytes))
	{
		pfree(d->bk);
		d->bk = NULL;
		return false;
	}
	d->bk_bytes = bytes;
	for (int i = 0; i < DU64G_BUCKETS; i++)
		if (d->bk[i].cap > 0)
			d->bk[i].p = MemoryContextAllocExtended(d->cx, (Size) d->bk[i].cap * sizeof(DuPair), MCXT_ALLOC_HUGE);
	for (uint64 i = 0; i < d->cap; i++)
	{
		const DuPair e = d->tab[i];
		DuBucket   *b;

		if (e.gid1 == 0)
			continue;
		b = bucket_of_h32(d, e.h32);
		b->p[b->n++] = e;
#ifndef DU_MASKED
		d->max_gid = Max(d->max_gid, e.gid1 - 1);
#endif
	}
	d->kept = d->count;
	DU_STAT(sift_du_stats.converted++);
	DU_STAT(sift_du_stats.visits += 2 * d->count);
	pfree(d->tab);
	d->tab = NULL;
	d->cap = 0;
#ifndef DU_MASKED
	pfree(d->gcount);
	d->gcount = NULL;
	d->gcap = 0;
#endif
	return true;
}

static void
buckets_free(DuSet *d)
{
	sift_phase_visit(sift_resource_id(agg_distinct_reduce, buckets_free_visits, count));
	for (int i = 0; d->bk != NULL && i < DU64G_BUCKETS; i++)
		if (d->bk[i].p != NULL)
			pfree(d->bk[i].p);
	if (d->bk != NULL)
		pfree(d->bk);
	if (d->tab != NULL)
		pfree(d->tab);
	if (d->scratch != NULL)
		pfree(d->scratch);
}
#endif
