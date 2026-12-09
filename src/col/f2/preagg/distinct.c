#include "col/f2/preagg/distinct.h"
#include "col/f2/part/format.h"
#include "port/pg_bitutils.h"
#include "core/varint.h"

/* The distinct values of a cell: the list (vals, then cap multiplicities of 1, 2 or 3 for >= 3) grows by doubling up to SIFT_PAG_DIST_LIST_MAX, the bitmap of dictionary codes comes with its first code */
static inline uint8 *
dist_mult(const SiftPreaggDistinct *a)
{
	return (uint8 *) (a->vals + a->cap);
}

static void
dist_grow(SiftPreaggDistinct *a)
{
	const uint16 cap = a->cap == 0 ? 4 : a->cap * 2;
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
	if (!a->over)
	{
		uint32 lo = 0;

		if (a->packed)
		{
			uint32 hi = a->n;

			while (lo < hi)
			{
				const uint32 mid = lo + (hi - lo) / 2;

				if (a->vals[mid] < v)
					lo = mid + 1;
				else
					hi = mid;
			}
		}
		else
			while (lo < a->n && a->vals[lo] != v)
				lo++;
		if (lo < a->n && a->vals[lo] == v)
		{
			dist_mult(a)[lo] = Min(3, dist_mult(a)[lo] + count);
			return;
		}
		if (a->n == (a->packed ? SIFT_PAG_DIST_PACKED_MAX : SIFT_PAG_DIST_LIST_MAX))
		{
			a->over = true;
			return;
		}
		if (a->n == a->cap)
			dist_grow(a);
		memmove(a->vals + lo + 1, a->vals + lo, (a->n - lo) * sizeof(int64));
		memmove(dist_mult(a) + lo + 1, dist_mult(a) + lo, a->n - lo);
		dist_mult(a)[lo] = count;
		a->vals[lo] = v;
		a->n++;
	}
}

typedef struct DistItem
{
	int64 value;
	uint8 count;
} DistItem;

static int
u32_cmp(const void *a, const void *b)
{
	const DistItem *x = a,
				   *y = b;

	return (x->value > y->value) - (x->value < y->value);
}

static void
write_small_int_set(SiftPartBuf *dist, const SiftPreaggDistinct *a)
{
	DistItem items[SIFT_PAG_DIST_LIST_MAX];
	int64 values[SIFT_PAG_DIST_LIST_MAX];
	uint8 counts[(SIFT_PAG_DIST_LIST_MAX + 3) / 4] = {0};

	for (int i = 0; i < a->n; i++)
		items[i] = (DistItem) {a->vals[i], dist_mult(a)[i]};
	qsort(items, a->n, sizeof(*items), u32_cmp);
	for (int i = 0; i < a->n; i++)
	{
		values[i] = items[i].value;
		counts[i >> 2] |= items[i].count << ((i & 3) * 2);
	}
	sift_part_buf_append(dist, values, a->n * sizeof(*values));
	sift_part_buf_append(dist, counts, (a->n + 3) / 4);
}

static uint8
write_int_set(SiftPartBuf *dist, const SiftPreaggDistinct *a)
{
	const uint32 fixed = a->n * sizeof(int64);
	const uint8 *counts = dist_mult(a);
	const uint32 nmult = (a->n + 3) / 4;
	uint8 *mult;
	uint32 packed = sizeof(int64);
	uint8 mode;

	for (uint32 i = 1; i < a->n; i++)
		packed += sift_varint_len((uint64) a->vals[i] - (uint64) a->vals[i - 1]);
	if (sizeof(a->n) + Min(packed, fixed) + nmult > UINT16_MAX)
		return SIFT_PDIST_OVERFLOW;
	mode = packed < fixed ? SIFT_PDIST_I64_DELTA : SIFT_PDIST_I64_FIXED;
	sift_part_buf_append(dist, &a->n, sizeof(a->n));
	if (mode == SIFT_PDIST_I64_DELTA)
	{
		sift_part_buf_append(dist, a->vals, sizeof(int64));
		for (uint32 i = 1; i < a->n; i++)
		{
			uint8 buf[10];
			uint8 *end = sift_put_varint(buf, (uint64) a->vals[i] - (uint64) a->vals[i - 1]);

			sift_part_buf_append(dist, buf, end - buf);
		}
	}
	else
		sift_part_buf_append(dist, a->vals, fixed);
	mult = palloc0(nmult);
	for (uint32 i = 0; i < a->n; i++)
		mult[i >> 2] |= counts[i] << ((i & 3) * 2);
	sift_part_buf_append(dist, mult, nmult);
	pfree(mult);
	return mode;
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
		if (a->n <= SIFT_PAG_DIST_LIST_MAX)
		{
			write_small_int_set(dist, a);
			ref.mode = SIFT_PDIST_I64_LIST;
			ref.count = a->n;
		}
		else
			ref.mode = write_int_set(dist, a);
	}
	SIFT_INVARIANT(dist->len - ref.off <= UINT16_MAX, "preagg distinct set length fits uint16");
	ref.len = (uint16) (dist->len - ref.off);
	return ref;
}
