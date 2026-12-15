#include "col/f2/preagg/distinct.h"
#include "col/f2/part/format.h"
#include "port/pg_bitutils.h"
#include "core/hash.h"
#include "core/varint.h"

/* Integer sets store values, saturated multiplicities, then the hash slots of packed sets. */
static inline uint8 *
dist_mult(const SiftPreaggDistinct *a)
{
	return (uint8 *) (a->vals + a->cap);
}

static uint16 *
dist_slots(const SiftPreaggDistinct *a)
{
	return (uint16 *) (dist_mult(a) + a->cap);
}

static uint32
dist_probe(const SiftPreaggDistinct *a, int64 v)
{
	const uint32 mask = 2 * a->cap - 1;
	const uint16 *slots = dist_slots(a);
	uint32 at = sift_fmix64((uint64) v) & mask;

	while (slots[at] != 0 && a->vals[slots[at] - 1] != v)
		at = (at + 1) & mask;
	return at;
}

static void
dist_grow(SiftPreaggDistinct *a)
{
	const uint16 cap = a->cap == 0 ? 4 : a->cap * 2;
	int64	   *vals = palloc((Size) cap * (sizeof(int64) + 1 + (a->packed ? 2 * sizeof(uint16) : 0)));

	if (a->n > 0)
	{
		memcpy(vals, a->vals, (Size) a->n * sizeof(int64));
		memcpy(vals + cap, dist_mult(a), a->n);
		pfree(a->vals);
	}
	a->vals = vals;
	a->cap = cap;
	if (a->packed)
	{
		uint16 *slots = dist_slots(a);

		memset(slots, 0, 2 * cap * sizeof(*slots));
		for (uint16 i = 0; i < a->n; i++)
			slots[dist_probe(a, a->vals[i])] = i + 1;
	}
}

void
sift_preagg_distinct_add(SiftPreaggDistinct *a, int64 v, const SiftDictEnc *dict, uint8 count)
{
	uint32 pos = 0;
	uint32 slot = 0;

	if (dict != NULL)
	{
		if (a->over)
			return;
		if (dict->n > SIFT_PAG_DIST_BM_BITS || (uint64) v >= dict->n)
		{
			a->over = true;
			return;
		}
		if ((v >> 3) >= a->bm_bytes)
		{
			const uint16 bytes = (dict->n + 7) / 8;

			a->bm = a->bm != NULL ? repalloc0(a->bm, a->bm_bytes, bytes) : palloc0(bytes);
			a->bm_bytes = bytes;
		}
		a->bm[v >> 3] |= (uint8) (1 << (v & 7));
		return;
	}
	if (a->over)
		return;
	if (a->cap == 0)
		dist_grow(a);
	if (a->packed)
	{
		slot = dist_probe(a, v);
		pos = dist_slots(a)[slot] == 0 ? a->n : dist_slots(a)[slot] - 1;
	}
	else
		while (pos < a->n && a->vals[pos] != v)
			pos++;
	if (pos < a->n)
	{
		dist_mult(a)[pos] = Min(3, dist_mult(a)[pos] + count);
		return;
	}
	if (a->n == (a->packed ? SIFT_PAG_DIST_PACKED_MAX : SIFT_PAG_DIST_LIST_MAX))
	{
		a->over = true;
		return;
	}
	if (a->n == a->cap)
	{
		dist_grow(a);
		if (a->packed)
			slot = dist_probe(a, v);
	}
	if (a->packed)
		dist_slots(a)[slot] = a->n + 1;
	dist_mult(a)[a->n] = count;
	a->vals[a->n++] = v;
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

static uint8
write_compact_int_set(SiftPartBuf *dist, const SiftPreaggDistinct *a)
{
	DistItem	small_items[SIFT_PAG_DIST_LIST_MAX];
	DistItem   *items = a->n <= SIFT_PAG_DIST_LIST_MAX ? small_items : palloc_array(DistItem, a->n);
	const uint32 fixed = (uint32) a->n * sizeof(int64);
	bool		all_one = true;
	uint32		delta_bytes;
	uint32		hdr_bytes;
	uint32		nmult;
	uint8		hdr;
	bool		use_fixed;

	for (uint32 i = 0; i < a->n; i++)
	{
		const uint8 c = dist_mult(a)[i];

		items[i] = (DistItem) {a->vals[i], c};
		if (c != 1)
			all_one = false;
	}
	if (a->n > 1)
		qsort(items, a->n, sizeof(*items), u32_cmp);
	delta_bytes = sift_varint_len(sift_zigzag(items[0].value));
	for (uint32 i = 1; i < a->n; i++)
		delta_bytes += sift_varint_len((uint64) items[i].value - (uint64) items[i - 1].value);
	use_fixed = fixed < delta_bytes;
	hdr_bytes = 1 + (a->n > 63 ? sift_varint_len(a->n) : 0);
	nmult = all_one ? 0 : (a->n + 3) / 4;
	if (hdr_bytes + (use_fixed ? fixed : delta_bytes) + nmult > UINT16_MAX)
	{
		if (items != small_items)
			pfree(items);
		return SIFT_PDIST_OVERFLOW;
	}
	hdr = (all_one ? SIFT_PDIST_C_ALL_ONE : 0) | (use_fixed ? SIFT_PDIST_C_FIXED : 0) |
		(uint8) (a->n <= 63 ? (a->n << 2) : 0);
	sift_part_buf_append(dist, &hdr, 1);
	if (a->n > 63)
	{
		uint8		buf[10];
		uint8	   *end = sift_put_varint(buf, a->n);

		sift_part_buf_append(dist, buf, (uint64) (end - buf));
	}
	if (!use_fixed)
	{
		uint8		buf[10];
		uint8	   *end = sift_put_varint(buf, sift_zigzag(items[0].value));

		sift_part_buf_append(dist, buf, (uint64) (end - buf));
		for (uint32 i = 1; i < a->n; i++)
		{
			end = sift_put_varint(buf, (uint64) items[i].value - (uint64) items[i - 1].value);
			sift_part_buf_append(dist, buf, (uint64) (end - buf));
		}
	}
	else
		for (uint32 i = 0; i < a->n; i++)
			sift_part_buf_append(dist, &items[i].value, sizeof(int64));
	if (!all_one)
	{
		uint8		small_mult[(SIFT_PAG_DIST_LIST_MAX + 3) / 4] = {0};
		uint8	   *mult = a->n <= SIFT_PAG_DIST_LIST_MAX ? small_mult : palloc0(nmult);

		for (uint32 i = 0; i < a->n; i++)
			mult[i >> 2] |= items[i].count << ((i & 3) * 2);
		sift_part_buf_append(dist, mult, nmult);
		if (mult != small_mult)
			pfree(mult);
	}
	if (items != small_items)
		pfree(items);
	return SIFT_PDIST_I64_DELTA_C;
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
		for (uint32 i = 0; i < a->bm_bytes; i++)
			cnt += pg_popcount32(a->bm[i]);
		if (cnt == 0)
			ref.mode = SIFT_PDIST_EMPTY;
		else if (cnt == 1)
		{
			for (uint32 i = 0; i < a->bm_bytes; i++)
				if (a->bm[i] != 0)
				{
					ref.off = i * 8 + (uint32) __builtin_ctz(a->bm[i]);
					ref.len = 0;
					ref.mode = SIFT_PDIST_INLINE_U32;
					ref.count = 1;
					return ref;
				}
		}
		else if (cnt <= SIFT_PAG_DIST_LIST_MAX && cnt * sizeof(uint32) < bytes)
		{
			uint32		k = 0;

			for (uint32 v = 0; v < (uint32) a->bm_bytes * 8 && k < cnt; v++)
				if (a->bm[v >> 3] & (1 << (v & 7)))
					codes[k++] = v;
			sift_part_buf_append(dist, codes, (uint64) cnt * sizeof(uint32));
			ref.mode = SIFT_PDIST_U32_LIST;
		}
		else if (bytes <= UINT16_MAX)
		{
			sift_part_buf_append(dist, a->bm, a->bm_bytes);
			sift_part_buf_zero(dist, bytes - a->bm_bytes);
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
		if (a->n == 1 && a->vals[0] >= INT32_MIN && a->vals[0] <= INT32_MAX)
		{
			ref.off = (uint32) (int32) a->vals[0];
			ref.len = 0;
			ref.mode = SIFT_PDIST_INLINE_I64;
			ref.count = dist_mult(a)[0];
			return ref;
		}
		ref.mode = write_compact_int_set(dist, a);
		ref.count = (uint8) (a->n <= 255 ? a->n : 0);
	}
	SIFT_INVARIANT(dist->len - ref.off <= UINT16_MAX, "preagg distinct set length fits uint16");
	ref.len = (uint16) (dist->len - ref.off);
	return ref;
}

SiftPreaggDistRef
sift_preagg_distinct_remap(SiftPartBuf *dist, const SiftPreaggDistRef *ref, const uint8 *bytes, const SiftDictEnc *dict)
{
	SiftPreaggDistinct remapped = {0};
	SiftPreaggDistRef result;

	if (ref->mode == SIFT_PDIST_INLINE_U32)
		sift_preagg_distinct_add(&remapped, dict->row_codes[ref->off], dict, 1);
	else if (ref->mode == SIFT_PDIST_DICT_BM)
	{
		for (uint32 i = 0; i < ref->len; i++)
			for (uint32 bits = bytes[i]; bits != 0; bits &= bits - 1)
				sift_preagg_distinct_add(&remapped, dict->row_codes[8 * i + __builtin_ctz(bits)], dict, 1);
	}
	else
	{
		Assert(ref->mode == SIFT_PDIST_U32_LIST);
		for (uint32 i = 0; i < ref->len; i += sizeof(uint32))
		{
			uint32 code;

			memcpy(&code, bytes + i, sizeof(code));
			sift_preagg_distinct_add(&remapped, dict->row_codes[code], dict, 1);
		}
	}
	result = sift_preagg_distinct_write(dist, &remapped, dict);
	if (remapped.bm != NULL)
		pfree(remapped.bm);
	return result;
}
