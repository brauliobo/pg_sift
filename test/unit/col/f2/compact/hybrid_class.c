/*
 * test/unit/col/f2/compact/hybrid_class.c - the granules a hybrid compaction rewrites (col/f2/compact/hybrid_class.c), against the sweeps it replaced: the forward and backward passes over
 * the granules in key order, repeated until no granule changes (a dirty key bound per epoch, one for an unknown epoch). Random inputs of a few parts, epochs, unknown epochs, small
 * granules and dirty ones over narrow keys (so that they overlap, touch and nest) give the same rewrites; 40000 granules that overlap in a chain or all nest close in linear time.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <time.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/journal.h"

#define KB			2
#define MAX_EPOCHS	4

typedef struct RefDirty
{
	bool		mixed;
	uint8		mixed_hi[KB];
	bool		has[MAX_EPOCHS];
	uint8		hi[MAX_EPOCHS][KB];
} RefDirty;

static void
ref_add(RefDirty *d, const SiftHybClassItem *it, const uint8 *hi)
{
	uint8	   *slot = it->epoch_ok ? d->hi[it->epoch_id] : d->mixed_hi;
	bool	   *has = it->epoch_ok ? &d->has[it->epoch_id] : &d->mixed;

	if (!*has || memcmp(hi, slot, KB) > 0)
		memcpy(slot, hi, KB);
	*has = true;
}

static bool
ref_overlaps(const RefDirty *d, int64 ep, const uint8 *lo)
{
	return (d->mixed && memcmp(lo, d->mixed_hi, KB) <= 0) || (d->has[ep] && memcmp(lo, d->hi[ep], KB) <= 0);
}

static void
invert(uint8 *dst, const uint8 *src)
{
	for (int k = 0; k < KB; k++)
		dst[k] = (uint8) ~src[k];
}

static bool
ref_small(SiftHybClassItem *items, const uint32 *p2i, uint32 g, uint32 nbr)
{
	SiftHybClassItem *it = &items[p2i[g]];
	const SiftHybClassItem *nb = &items[p2i[nbr]];

	if (it->rewrite || !it->small || !nb->rewrite || (it->epoch_ok && nb->epoch_ok && it->epoch_id != nb->epoch_id))
		return false;
	it->rewrite = true;
	return true;
}

/* The sweeps of classify_granules before hybrid_class.c, over items sorted by (lo, hi, part, granule) */
static void
ref_close(SiftHybClassItem *items, uint32 total, int nparts, const uint32 *ng, uint32 **p2idx)
{
	uint32	   *active = palloc(Max(total, 1) * sizeof(uint32));
	bool		changed;

	do
	{
		RefDirty	dm = {0};
		int			nact = 0;

		changed = false;
		for (uint32 i = 0; i < total; i++)
		{
			SiftHybClassItem *cur = &items[i];
			int			keep = 0;

			for (int a = 0; a < nact; a++)
			{
				SiftHybClassItem *act = &items[active[a]];

				if (act->rewrite)
				{
					ref_add(&dm, act, act->hi);
					continue;
				}
				if (memcmp(act->hi, cur->lo, KB) < 0)
					continue;
				if ((cur->rewrite && (!cur->epoch_ok || act->epoch_id == cur->epoch_id)) ||
					(!cur->rewrite && act->p != cur->p && act->epoch_id == cur->epoch_id))
				{
					act->rewrite = cur->rewrite = changed = true;
					ref_add(&dm, act, act->hi);
					continue;
				}
				active[keep++] = active[a];
			}
			nact = keep;
			if (!cur->rewrite && cur->epoch_ok && ref_overlaps(&dm, cur->epoch_id, cur->lo))
				cur->rewrite = changed = true;
			if (cur->rewrite)
				ref_add(&dm, cur, cur->hi);
			else
				active[nact++] = i;
		}
		memset(&dm, 0, sizeof(dm));
		for (uint32 i = total; i-- > 0;)
		{
			SiftHybClassItem *cur = &items[i];
			uint8		inv[KB];

			if (!cur->rewrite && cur->epoch_ok)
			{
				invert(inv, cur->hi);
				if (ref_overlaps(&dm, cur->epoch_id, inv))
					cur->rewrite = changed = true;
			}
			if (cur->rewrite)
			{
				invert(inv, cur->lo);
				ref_add(&dm, cur, inv);
			}
		}
		for (int p = 0; p < nparts; p++)
		{
			for (uint32 g = 1; g < ng[p]; g++)
				changed |= ref_small(items, p2idx[p], g, g - 1);
			for (uint32 g = ng[p]; g > 1; g--)
				changed |= ref_small(items, p2idx[p], g - 2, g - 1);
		}
	} while (changed);
	pfree(active);
}

static int
by_lo_hi(const void *a, const void *b)
{
	const SiftHybClassItem *x = a,
			   *y = b;
	int			c = memcmp(x->lo, y->lo, KB);

	if (c == 0)
		c = memcmp(x->hi, y->hi, KB);
	if (c == 0 && x->p != y->p)
		c = x->p < y->p ? -1 : 1;
	return c != 0 ? c : (x->g > y->g) - (x->g < y->g);
}

static void
put_key(uint8 *k, uint32 v)
{
	k[0] = (uint8) (v >> 8);
	k[1] = (uint8) v;
}

static uint32
rnd(uint64 *s, uint32 n)
{
	*s = *s * 6364136223846793005ULL + 1442695040888963407ULL;
	return (uint32) (*s >> 33) % n;
}

/* One random case: the closure and the sweeps from the same start give the same granules rewritten */
static bool
same_as_sweeps(uint64 seed)
{
	uint64		s = seed;
	int			nparts = 1 + rnd(&s, 4);
	uint32		ng[4],
				total = 0,
			   *p2idx[4];
	uint32		span = 4 + rnd(&s, 200),
				width = 1 + rnd(&s, 12);
	int			nep = 1 + rnd(&s, MAX_EPOCHS),
				dirty_pct = rnd(&s, 12),
				unk_pct = rnd(&s, 3) == 0 ? rnd(&s, 6) : 0,
				small_pct = rnd(&s, 60);
	SiftHybClassItem *a,
			   *b;
	bool		same = true;

	for (int p = 0; p < nparts; p++)
		total += ng[p] = rnd(&s, 40);
	a = palloc0(Max(total, 1) * sizeof(SiftHybClassItem));
	for (int p = 0, idx = 0; p < nparts; p++)
	{
		uint32		at = rnd(&s, span);

		for (uint32 g = 0; g < ng[p]; g++, idx++)
		{
			SiftHybClassItem *it = &a[idx];
			uint32		lo = at + rnd(&s, 3),
						hi = lo + rnd(&s, width);

			it->p = (uint16) p;
			it->g = g;
			it->epoch_ok = (int) rnd(&s, 100) >= unk_pct;
			it->epoch_id = it->epoch_ok ? rnd(&s, nep) : 0;
			it->rewrite = !it->epoch_ok || (int) rnd(&s, 100) < dirty_pct;
			it->small = (int) rnd(&s, 100) < small_pct;
			put_key(it->lo, lo);
			put_key(it->hi, hi);
			at = rnd(&s, 4) == 0 ? lo : hi;
		}
	}
	qsort(a, total, sizeof(SiftHybClassItem), by_lo_hi);
	b = memcpy(palloc(Max(total, 1) * sizeof(SiftHybClassItem)), a, total * sizeof(SiftHybClassItem));
	for (int p = 0; p < nparts; p++)
		p2idx[p] = palloc(Max(ng[p], 1) * sizeof(uint32));
	for (uint32 i = 0; i < total; i++)
		p2idx[a[i].p][a[i].g] = i;
	ref_close(a, total, nparts, ng, p2idx);
	sift_hyb_class_close(b, total, KB);
	for (uint32 i = 0; i < total; i++)
		same &= a[i].rewrite == b[i].rewrite;
	for (int p = 0; p < nparts; p++)
		pfree(p2idx[p]);
	pfree(a);
	pfree(b);
	return same;
}

static void
test_same_as_sweeps(void)
{
	int			differ = 0;

	for (uint64 seed = 1; seed <= 20000; seed++)
		if (!same_as_sweeps(seed))
		{
			if (differ++ == 0)
				SIFT_CHECKF(false, "seed %llu: the closure and the sweeps rewrite different granules", (unsigned long long) seed);
		}
	SIFT_CHECKF(differ == 0, "%d of 20000 random inputs differ", differ);
}

static long
close_ms(SiftHybClassItem *items, uint32 n, uint32 *rewritten)
{
	struct timespec t0,
				t1;

	clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t0);
	sift_hyb_class_close(items, n, KB);
	clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t1);
	*rewritten = 0;
	for (uint32 i = 0; i < n; i++)
		*rewritten += items[i].rewrite;
	return (t1.tv_sec - t0.tv_sec) * 1000 + (t1.tv_nsec - t0.tv_nsec) / 1000000;
}

/*
 * Linear time in the granules where the sweeps were quadratic: a part whose granules each overlap the next with one granule of another part over its first key rewrites whole, and
 * a part whose clean granules all overlap each other (the active list of the sweeps held every one of them) rewrites none.
 */
static void
test_large_inputs(void)
{
	enum
	{
		N = 40000
	};
	SiftHybClassItem *items = palloc0((N + 1) * sizeof(SiftHybClassItem));
	uint32		rewritten;
	long		ms;

	for (uint32 g = 0; g < N; g++)
	{
		items[g + 1].g = g;
		items[g + 1].epoch_ok = true;
		put_key(items[g + 1].lo, g);
		put_key(items[g + 1].hi, g + 1);
	}
	items[0].p = 1;
	items[0].epoch_ok = true;
	ms = close_ms(items, N + 1, &rewritten);
	SIFT_CHECKF(rewritten == N + 1 && ms < 1000, "chain: %u of %u granules rewritten in %ld ms", rewritten, N + 1, ms);
	memset(items, 0, (N + 1) * sizeof(SiftHybClassItem));
	for (uint32 g = 0; g <= N; g++)
	{
		items[g].g = g;
		items[g].epoch_ok = true;
		put_key(items[g].lo, g % 7);
		put_key(items[g].hi, UINT16_MAX - g % 5);
	}
	ms = close_ms(items, N + 1, &rewritten);
	SIFT_CHECKF(rewritten == 0 && ms < 1000, "nested: %u granules rewritten in %ld ms", rewritten, ms);
	pfree(items);
}

int
main(void)
{
	test_same_as_sweeps();
	test_large_inputs();
	return sift_check_summary();
}
