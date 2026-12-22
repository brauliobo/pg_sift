/*
 * col/f2/cube/heap.c - the heaps of a summary build. A binary max-heap over the indexes of the keys of a run, ordered by a size the owner keeps in an array: the
 * key that holds the most open bytes is the top, found in O(1), and a key whose size changed moves in O(log n); it replaces a scan of every key at
 * each eviction. And the min-heap of the newest rows of one ring of a key (the ring: topk.c), whose array grows with the rows the key has.
 */
/* check-memory: allow-allocs the arrays follow the keys a run of the build holds (8 bytes a key), which its budget bounds */
#include "core/host.h"

#include "col/f2/cube/int.h"

#define NOT_IN_HEAP UINT32_MAX

void
sift_mheap_init(SiftMaxHeap *h, uint32 cap, const Size *size)
{
	h->n = 0;
	h->cmps = 0;
	h->cap = Max(cap, 1);
	h->size = size;
	h->ord = palloc(sizeof(uint32) * h->cap);
	h->pos = palloc(sizeof(uint32) * h->cap);
	memset(h->pos, 0xFF, sizeof(uint32) * h->cap);
}

void
sift_mheap_grow(SiftMaxHeap *h, uint32 cap, const Size *size)
{
	h->size = size;
	if (cap <= h->cap)
		return;
	h->ord = repalloc(h->ord, sizeof(uint32) * cap);
	h->pos = repalloc(h->pos, sizeof(uint32) * cap);
	memset(h->pos + h->cap, 0xFF, sizeof(uint32) * (cap - h->cap));
	h->cap = cap;
}

void
sift_mheap_free(SiftMaxHeap *h)
{
	pfree(h->ord);
	pfree(h->pos);
}

static inline bool
bigger(SiftMaxHeap *h, uint32 i, uint32 j)
{
	h->cmps++;
	return h->size[h->ord[i]] > h->size[h->ord[j]];
}

static void
swap(SiftMaxHeap *h, uint32 i, uint32 j)
{
	uint32		t = h->ord[i];

	h->ord[i] = h->ord[j];
	h->ord[j] = t;
	h->pos[h->ord[i]] = i;
	h->pos[h->ord[j]] = j;
}

static void
sift_up(SiftMaxHeap *h, uint32 i)
{
	while (i > 0 && bigger(h, i, (i - 1) / 2))
	{
		swap(h, i, (i - 1) / 2);
		i = (i - 1) / 2;
	}
}

static void
sift_down(SiftMaxHeap *h, uint32 i)
{
	for (;;)
	{
		uint32		l = 2 * i + 1,
					r = l + 1,
					m = i;

		if (l < h->n && bigger(h, l, m))
			m = l;
		if (r < h->n && bigger(h, r, m))
			m = r;
		if (m == i)
			return;
		swap(h, i, m);
		i = m;
	}
}

void
sift_mheap_set(SiftMaxHeap *h, uint32 k)
{
	if (h->pos[k] == NOT_IN_HEAP)
	{
		h->ord[h->n] = k;
		h->pos[k] = h->n++;
	}
	sift_up(h, h->pos[k]);
	sift_down(h, h->pos[k]);
}

void
sift_mheap_remove(SiftMaxHeap *h, uint32 k)
{
	uint32		i = h->pos[k];

	if (i == NOT_IN_HEAP)
		return;
	swap(h, i, h->n - 1);
	h->n--;
	h->pos[k] = NOT_IN_HEAP;
	if (i < h->n)
		sift_mheap_set(h, h->ord[i]);
}

uint32
sift_mheap_top(const SiftMaxHeap *h)
{
	return h->n == 0 ? UINT32_MAX : h->ord[0];
}

int
sift_newest_cmp(const SiftScopeNewest *a, const SiftScopeNewest *b)
{
	if (a->time != b->time)
		return a->time < b->time ? -1 : 1;
	if (a->gidx != b->gidx)
		return a->gidx < b->gidx ? -1 : 1;
	return a->row_ord < b->row_ord ? -1 : a->row_ord > b->row_ord;
}

void
sift_topk_order_add(SiftTopKOrder *o, MemoryContext cx, uint32 base, uint32 rank)
{
	SIFT_INVARIANT(o->nparts == 0 || o->base[o->nparts - 1] < base, "scope ring: part at granule %u below the last", base);
	if (o->nparts == o->cap)
	{
		o->cap = Max(o->cap * 2, 16);
		SIFT_REGROW_IN(cx, o->base, sizeof(uint32) * o->cap);
		SIFT_REGROW_IN(cx, o->rank, sizeof(uint32) * o->cap);
	}
	o->base[o->nparts] = base;
	o->rank[o->nparts++] = rank;
}

static uint32
order_rank(const SiftTopKOrder *o, uint32 gidx)
{
	uint32		lo = 0,
				hi = o->nparts;

	SIFT_INVARIANT(hi > 0 && gidx >= o->base[0], "scope ring: granule %u before the first part", gidx);
	while (hi - lo > 1)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (o->base[mid] <= gidx)
			lo = mid;
		else
			hi = mid;
	}
	return o->rank[lo];
}

/* sift_newest_cmp, with the ties of time across parts broken by their rank in the order of the heap */
static int
ring_cmp(const SiftTopKHeap *h, const SiftScopeNewest *a, const SiftScopeNewest *b)
{
	if (h->order != NULL && a->time == b->time && a->gidx != b->gidx)
	{
		uint32		ra = order_rank(h->order, a->gidx),
					rb = order_rank(h->order, b->gidx);

		if (ra != rb)
			return ra < rb ? -1 : 1;
	}
	return sift_newest_cmp(a, b);
}

static inline uint32
depth_of(const SiftTopKHeap *h)
{
	return h->depth != 0 ? h->depth : SIFT_SCOPE_TOPK_CAP;
}

bool
sift_topk_truncated(const SiftTopKHeap *h)
{
	return h->invalid || (h->dropped && depth_of(h) < SIFT_SCOPE_TOPK_CAP);
}

void
sift_topk_invalidate(SiftTopKHeap *h)
{
	h->n = 0;
	h->dropped = true;
	h->invalid = true;
	h->excl_bits = 0;
}

bool
sift_topk_wants(SiftTopKHeap *h, int64 time)
{
	if (h->invalid)
		return false;
	const bool	wants = h->n < depth_of(h) || time >= h->e[0].time;

	h->dropped |= !wants;
	return wants;
}

static inline void
heap_swap(SiftTopKHeap *h, uint32 i, uint32 j)
{
	const SiftScopeNewest t = h->e[i];
	const uint64 bi = (h->excl_bits >> i) & 1;
	const uint64 bj = (h->excl_bits >> j) & 1;

	h->e[i] = h->e[j];
	h->e[j] = t;
	if (bi != bj)
		h->excl_bits ^= (UINT64_C(1) << i) | (UINT64_C(1) << j);
}

static inline void
heap_set_excl(SiftTopKHeap *h, uint32 i, bool excl)
{
	if (excl)
		h->excl_bits |= UINT64_C(1) << i;
	else
		h->excl_bits &= ~(UINT64_C(1) << i);
}

static void
heap_sift_down(SiftTopKHeap *h, uint32 i)
{
	for (;;)
	{
		uint32		l = 2 * i + 1,
					r = l + 1,
					m = i;

		if (l < h->n && ring_cmp(h, &h->e[l], &h->e[m]) < 0)
			m = l;
		if (r < h->n && ring_cmp(h, &h->e[r], &h->e[m]) < 0)
			m = r;
		if (m == i)
			return;
		heap_swap(h, i, m);
		i = m;
	}
}

void
sift_topk_offer_excl(SiftTopKHeap *h, int64 time, uint32 gidx, uint32 row_ord, bool excl)
{
	if (h->invalid)
		return;
	const SiftScopeNewest c = {time, gidx, row_ord};

	if (h->n < depth_of(h))
	{
		uint32		i = h->n++;

		if (i == h->cap)
		{
			/* MEM[MEM-SCOPE-09]: key ring heap array grown with rows (4, 16, depth * 16 B; was 1,040 B/ring) */
			h->cap = Min(Max(h->cap * 4, 4), depth_of(h));
			h->e = h->e == NULL ? palloc(h->cap * sizeof(*h->e)) : repalloc(h->e, h->cap * sizeof(*h->e));
		}
		h->e[i] = c;
		heap_set_excl(h, i, excl);
		for (; i > 0 && ring_cmp(h, &h->e[i], &h->e[(i - 1) / 2]) < 0; i = (i - 1) / 2)
			heap_swap(h, i, (i - 1) / 2);
	}
	else
	{
		h->dropped = true;
		if (ring_cmp(h, &c, &h->e[0]) > 0)
		{
			h->e[0] = c;
			heap_set_excl(h, 0, excl);
			heap_sift_down(h, 0);
		}
	}
}

void
sift_topk_offer(SiftTopKHeap *h, int64 time, uint32 gidx, uint32 row_ord)
{
	sift_topk_offer_excl(h, time, gidx, row_ord, false);
}

void
sift_topk_release(SiftTopKHeap *h)
{
	if (h->e != NULL)
		pfree(h->e);
	h->e = NULL;
	h->n = h->cap = 0;
	h->excl_bits = 0;
}

static int
newest_desc(const void *a, const void *b, void *h)
{
	return -ring_cmp(h, a, b);
}

typedef struct TopKIdx
{
	SiftScopeNewest e;
	uint8		excl;
} TopKIdx;

static int
topk_idx_desc(const void *a, const void *b, void *h)
{
	return -ring_cmp(h, &((const TopKIdx *) a)->e, &((const TopKIdx *) b)->e);
}

uint64
sift_topk_excl_mask(const SiftTopKHeap *h)
{
	TopKIdx		s[SIFT_SCOPE_TOPK_CAP];
	uint64		mask = 0;

	if (h->excl_bits == 0 || h->n == 0)
		return 0;
	for (uint32 i = 0; i < h->n; i++)
		s[i] = (TopKIdx) {h->e[i], (uint8) ((h->excl_bits >> i) & 1)};
	qsort_arg(s, h->n, sizeof(TopKIdx), topk_idx_desc, (void *) h);
	for (uint32 i = 0; i < h->n; i++)
		if (s[i].excl)
			mask |= UINT64_C(1) << i;
	return mask;
}

static inline uint32
loc_pack(uint32 gidx, uint32 row_ord)
{
	return (gidx << SIFT_GRANULE_ROW_BITS) | (row_ord & SIFT_GRANULE_ROW_MASK);
}

uint32
sift_topk_write(const SiftTopKHeap *h, bool wide, StringInfo out)
{
	SiftScopeNewest s[SIFT_SCOPE_TOPK_CAP];

	for (uint32 i = 0; i < h->n; i++)
		s[i] = h->e[i];
	qsort_arg(s, h->n, sizeof(SiftScopeNewest), newest_desc, (void *) h);
	for (uint32 i = 0; i < h->n; i++)
	{
		const int64 time = i == 0 ? s[0].time : (int64) ((uint64) s[i - 1].time - (uint64) s[i].time);

		SIFT_INVARIANT(wide || s[i].gidx < SIFT_TOPK_COMPACT_GRANS, "scope ring: granule %u does not fit a compact entry", s[i].gidx);
		/* STOR[STOR-SCOPE-07]: ring entry wire, fixed 12 B compact or 16 B wide (varint deferred 6.1+) */
		if (wide)
		{
			SiftScopeTopKEntryWide e = {time, s[i].gidx, (uint16) s[i].row_ord, 0};

			appendBinaryStringInfo(out, (char *) &e, sizeof(e));
		}
		else
		{
			SiftScopeTopKEntry e = {time, loc_pack(s[i].gidx, s[i].row_ord)};

			appendBinaryStringInfo(out, (char *) &e, sizeof(e));
		}
	}
	return h->n;
}
