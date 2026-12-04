/*
 * col/f2/compact/hybrid_class.c - the granules a hybrid compaction rewrites (hybrid.h SiftHybClassItem): the least set that holds the granules rewritten from the start and is closed under
 *   - overlap: a rewritten granule rewrites every granule of its epoch whose keys overlap it, one of an unknown epoch every granule whose keys overlap it;
 *   - mix: two granules of different parts and one epoch whose keys overlap are both rewritten;
 *   - fill: a small granule follows a rewritten neighbour of its part of the same or an unknown epoch.
 * Under overlap the granules of an epoch rewrite by components (runs of overlapping keys, in key order), so the closure is a walk over components: O(G log G) for G granules.
 */
#include "core/host.h"

#include "col/f2/compact/hybrid.h"

typedef struct ClassClose
{
	SiftHybClassItem *items;
	uint32	   *comp;			/* per granule: its component, or UINT32_MAX for an unknown epoch */
	uint32	   *order;			/* the granules of a known epoch by (epoch, lo) */
	uint32	   *start;			/* per component: its first place in order; start[ncomp] closes the last */
	uint32	   *by_gran;		/* the granules by (part, granule) */
	uint32	   *place;			/* per granule: its place in by_gran */
	bool	   *queued;
	uint32	   *queue;
	uint32		nqueue;
	uint32		n;
	uint8		kb;
} ClassClose;

static int
by_epoch_lo(const void *a, const void *b, void *arg)
{
	const ClassClose *cc = arg;
	const SiftHybClassItem *x = &cc->items[*(const uint32 *) a],
			   *y = &cc->items[*(const uint32 *) b];

	if (x->epoch_id != y->epoch_id)
		return x->epoch_id < y->epoch_id ? -1 : 1;
	return memcmp(x->lo, y->lo, cc->kb);
}

static int
by_lo(const void *a, const void *b, void *arg)
{
	const ClassClose *cc = arg;

	return memcmp(cc->items[*(const uint32 *) a].lo, cc->items[*(const uint32 *) b].lo, cc->kb);
}

static int
by_part_gran(const void *a, const void *b, void *arg)
{
	const ClassClose *cc = arg;
	const SiftHybClassItem *x = &cc->items[*(const uint32 *) a],
			   *y = &cc->items[*(const uint32 *) b];

	if (x->p != y->p)
		return x->p < y->p ? -1 : 1;
	return x->g < y->g ? -1 : x->g > y->g;
}

static void
mark(ClassClose *cc, uint32 c)
{
	if (!cc->queued[c])
	{
		cc->queued[c] = true;
		cc->queue[cc->nqueue++] = c;
	}
}

/* The components of the granules of a known epoch, by (epoch, lo): a run whose next key starts past the highest key of the run so far ends it */
static uint32
build_components(ClassClose *cc)
{
	uint32		nok = 0,
				ncomp = 0;
	const uint8 *run_hi = NULL;

	for (uint32 i = 0; i < cc->n; i++)
	{
		cc->comp[i] = UINT32_MAX;
		if (cc->items[i].epoch_ok)
			cc->order[nok++] = i;
	}
	qsort_arg(cc->order, nok, sizeof(uint32), by_epoch_lo, cc);
	for (uint32 k = 0; k < nok; k++)
	{
		const SiftHybClassItem *it = &cc->items[cc->order[k]];

		if (k == 0 || it->epoch_id != cc->items[cc->order[k - 1]].epoch_id || memcmp(it->lo, run_hi, cc->kb) > 0)
		{
			cc->start[ncomp++] = k;
			run_hi = it->hi;
		}
		else if (memcmp(it->hi, run_hi, cc->kb) > 0)
			run_hi = it->hi;
		cc->comp[cc->order[k]] = ncomp - 1;
	}
	cc->start[ncomp] = nok;
	return ncomp;
}

/*
 * A component rewrites whole when a granule of it is rewritten from the start or two of its granules from different parts overlap: in key order, the highest key so far of the parts
 * other than the granule's own reaches its low key. The highest key so far and the highest of the other parts than its own are all that question needs.
 */
static bool
component_seeded(const ClassClose *cc, uint32 c)
{
	const uint8 *top = NULL,
			   *second = NULL;
	uint16		top_part = 0;

	for (uint32 k = cc->start[c]; k < cc->start[c + 1]; k++)
	{
		const SiftHybClassItem *it = &cc->items[cc->order[k]];
		const uint8 *other = it->p != top_part ? top : second;

		if (it->rewrite || (other != NULL && memcmp(other, it->lo, cc->kb) >= 0))
			return true;
		if (top != NULL && it->p == top_part)
		{
			if (memcmp(it->hi, top, cc->kb) > 0)
				top = it->hi;
		}
		else if (top == NULL || memcmp(it->hi, top, cc->kb) > 0)
		{
			second = top;
			top = it->hi;
			top_part = it->p;
		}
		else if (second == NULL || memcmp(it->hi, second, cc->kb) > 0)
			second = it->hi;
	}
	return false;
}

/* The granules of a known epoch whose keys overlap one of an unknown epoch: the keys of those merged into disjoint ranges by low key, and each granule looked up in them */
static void
mark_unknown_overlaps(ClassClose *cc)
{
	uint32	   *unk = palloc(Max(cc->n, 1) * sizeof(uint32));
	const uint8 **seg_lo = palloc(Max(cc->n, 1) * sizeof(uint8 *)),
			  **seg_hi = palloc(Max(cc->n, 1) * sizeof(uint8 *));
	uint32		nunk = 0,
				nseg = 0;

	for (uint32 i = 0; i < cc->n; i++)
		if (!cc->items[i].epoch_ok)
			unk[nunk++] = i;
	qsort_arg(unk, nunk, sizeof(uint32), by_lo, cc);
	for (uint32 k = 0; k < nunk; k++)
	{
		const SiftHybClassItem *it = &cc->items[unk[k]];

		if (nseg > 0 && memcmp(it->lo, seg_hi[nseg - 1], cc->kb) <= 0)
		{
			if (memcmp(it->hi, seg_hi[nseg - 1], cc->kb) > 0)
				seg_hi[nseg - 1] = it->hi;
		}
		else
		{
			seg_lo[nseg] = it->lo;
			seg_hi[nseg++] = it->hi;
		}
	}
	for (uint32 i = 0; nseg > 0 && i < cc->n; i++)
	{
		const SiftHybClassItem *it = &cc->items[i];
		uint32		lo = 0,
					hi = nseg;

		if (!it->epoch_ok)
			continue;
		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (memcmp(seg_lo[mid], it->hi, cc->kb) <= 0)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo > 0 && memcmp(seg_hi[lo - 1], it->lo, cc->kb) >= 0)
			mark(cc, cc->comp[i]);
	}
	pfree(unk);
	pfree(seg_lo);
	pfree(seg_hi);
}

static void
fill_neighbour(ClassClose *cc, const SiftHybClassItem *from, int64 k)
{
	const SiftHybClassItem *nb;

	if (k < 0 || k >= cc->n)
		return;
	nb = &cc->items[cc->by_gran[k]];
	if (nb->p == from->p && nb->small && nb->epoch_ok && (!from->epoch_ok || nb->epoch_id == from->epoch_id))
		mark(cc, cc->comp[cc->by_gran[k]]);
}

static void
fill_neighbours(ClassClose *cc, uint32 i)
{
	fill_neighbour(cc, &cc->items[i], (int64) cc->place[i] - 1);
	fill_neighbour(cc, &cc->items[i], (int64) cc->place[i] + 1);
}

void
sift_hyb_class_close(SiftHybClassItem *items, uint32 n, uint8 kb)
{
	ClassClose	cc = {.items = items,.n = n,.kb = kb};
	uint32		ncomp;
	Size		sz = Max(n, 1) * sizeof(uint32);

	cc.comp = palloc(sz);
	cc.order = palloc(sz);
	cc.start = palloc(sz + sizeof(uint32));
	cc.by_gran = palloc(sz);
	cc.place = palloc(sz);
	cc.queue = palloc(sz);
	cc.queued = palloc0(Max(n, 1));
	ncomp = build_components(&cc);
	for (uint32 i = 0; i < n; i++)
		cc.by_gran[i] = i;
	qsort_arg(cc.by_gran, n, sizeof(uint32), by_part_gran, &cc);
	for (uint32 k = 0; k < n; k++)
		cc.place[cc.by_gran[k]] = k;
	for (uint32 c = 0; c < ncomp; c++)
		if (component_seeded(&cc, c))
			mark(&cc, c);
	mark_unknown_overlaps(&cc);
	for (uint32 i = 0; i < n; i++)
		if (!items[i].epoch_ok)
			fill_neighbours(&cc, i);
	for (uint32 q = 0; q < cc.nqueue; q++)
		for (uint32 k = cc.start[cc.queue[q]]; k < cc.start[cc.queue[q] + 1]; k++)
		{
			items[cc.order[k]].rewrite = true;
			fill_neighbours(&cc, cc.order[k]);
		}
	pfree(cc.comp);
	pfree(cc.order);
	pfree(cc.start);
	pfree(cc.by_gran);
	pfree(cc.place);
	pfree(cc.queue);
	pfree(cc.queued);
}
