#include "col/f2/preagg/distinct.h"
#include "col/f2/part/format.h"
#include "port/pg_bitutils.h"

/* The distinct values of a cell: the list (vals, then cap multiplicities of 1, 2 or 3 for >= 3) grows by doubling up to SIFT_PAG_DIST_LIST_MAX, the bitmap of dictionary codes comes with its first code */
static inline uint8 *
dist_mult(const SiftPreaggDistinct *a)
{
	return (uint8 *) (a->vals + a->cap);
}

static void
dist_grow(SiftPreaggDistinct *a)
{
	const uint8 cap = a->cap == 0 ? 4 : (uint8) (a->cap * 2);
	int64	   *vals = palloc((Size) cap * (sizeof(int64) + 1));

	if (a->n > 0)
	{
		memcpy(vals, a->vals, (Size) a->n * sizeof(int64));
		memcpy(vals + cap, dist_mult(a), a->n);
		pfree(a->vals);
	}
	a->vals = vals;
	a->cap = cap;
}

void
sift_preagg_distinct_add(SiftPreaggDistinct *a, int64 v, const SiftDictEnc *dict, uint8 count)
{
	if (dict != NULL)
	{
		if (a->over)
			return;
		if (dict->n > SIFT_PAG_DIST_BM_BITS || (uint64) v >= dict->n)
		{
			a->over = true;
			return;
		}
		if (a->bm == NULL)
			a->bm = palloc0((dict->n + 7) / 8);
		a->bm[v >> 3] |= (uint8) (1 << (v & 7));
		return;
	}
	if (a->over)
		return;
	for (uint32 i = 0; i < a->n; i++)
		if (a->vals[i] == v)
		{
			dist_mult(a)[i] = Min(3, dist_mult(a)[i] + count);
			return;
		}
	if (a->n == SIFT_PAG_DIST_LIST_MAX)
	{
		a->over = true;
		return;
	}
	if (a->n == a->cap)
		dist_grow(a);
	dist_mult(a)[a->n] = count;
	a->vals[a->n++] = v;
}

typedef struct DistItem
{
	int64		v;
	uint8		mult;
} DistItem;

static int
u32_cmp(const void *a, const void *b)
{
	const int64 x = ((const DistItem *) a)->v,
				y = ((const DistItem *) b)->v;

	return x < y ? -1 : x > y;
}

/* The set of distinct values as the bytes it is stored in, appended to the stream of the granule */
SiftPreaggDistRef
sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *a, const SiftDictEnc *dict)
{
	SiftPreaggDistRef ref = {.off = (uint32) dist->len};

	if (dict != NULL)
	{
		const uint32 bytes = (dict->n + 7) / 8;
		uint32		cnt = 0;
		uint32		codes[SIFT_PAG_DIST_LIST_MAX];

		if (a->over)
		{
			ref.mode = SIFT_PDIST_OVERFLOW;
			return ref;
		}
		for (uint32 i = 0; a->bm != NULL && i < bytes; i++)
			cnt += pg_popcount32(a->bm[i]);
		if (cnt == 0)
			ref.mode = SIFT_PDIST_EMPTY;
		else if (cnt <= SIFT_PAG_DIST_LIST_MAX && cnt * sizeof(uint32) < bytes)
		{
			uint32		k = 0;

			for (uint32 v = 0; v < dict->n && k < lengthof(codes); v++)
				if (a->bm[v >> 3] & (1 << (v & 7)))
					codes[k++] = v;
			sift_part_buf_append(dist, codes, (uint64) cnt * sizeof(uint32));
			ref.mode = SIFT_PDIST_U32_LIST;
		}
		else if (bytes <= UINT16_MAX)
		{
			sift_part_buf_append(dist, a->bm, bytes);
			ref.mode = SIFT_PDIST_DICT_BM;
		}
		else
		{
			a->over = true;
			ref.mode = SIFT_PDIST_OVERFLOW;
		}
	}
	else if (a->over)
		ref.mode = SIFT_PDIST_OVERFLOW;
	else if (a->n > 0)
	{
		DistItem	items[SIFT_PAG_DIST_LIST_MAX];
		int64		vals[SIFT_PAG_DIST_LIST_MAX];
		uint8		mbytes[(SIFT_PAG_DIST_LIST_MAX + 3) / 4] = {0};

		for (uint32 i = 0; i < a->n; i++)
			items[i] = (DistItem) {a->vals[i], dist_mult(a)[i]};
		qsort(items, a->n, sizeof(DistItem), u32_cmp);
		for (uint32 i = 0; i < a->n; i++)
		{
			vals[i] = items[i].v;
			mbytes[i >> 2] |= (uint8) ((items[i].mult & 3) << ((i & 3) * 2));
		}
		sift_part_buf_append(dist, vals, (uint64) a->n * sizeof(int64));
		sift_part_buf_append(dist, mbytes, (a->n + 3) / 4);
		ref.mode = SIFT_PDIST_I64_LIST;
		ref.count = (uint8) a->n;
	}
	SIFT_INVARIANT(dist->len - ref.off <= UINT16_MAX, "preagg distinct set length fits uint16");
	ref.len = (uint16) (dist->len - ref.off);
	return ref;
}
