#include "col/f2/preagg/distinct.h"
#include "col/f2/part/format.h"
#include "port/pg_bitutils.h"
#include "core/hash.h"
#include "core/varint.h"

/* Integer sets store values, multiplicities, then the hash slots of packed sets. */
static inline uint32 *
dist_mult(const SiftPreaggDistinct *a)
{
	return (uint32 *) (a->vals + a->cap);
}

/* A multiplicity plus another, three or more not known when either is */
static inline uint32
mult_add(uint32 a, uint32 b)
{
	return a >= SIFT_PDIST_MULT_SAT - b ? SIFT_PDIST_MULT_SAT : a + b;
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
	int64	   *vals = palloc((Size) cap * (sizeof(int64) + sizeof(uint32) + (a->packed ? 2 * sizeof(uint16) : 0)));

	if (a->n > 0)
	{
		memcpy(vals, a->vals, (Size) a->n * sizeof(int64));
		memcpy(vals + cap, dist_mult(a), (Size) a->n * sizeof(uint32));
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
sift_preagg_distinct_add(SiftPreaggDistinct *a, int64 v, const SiftDictEnc *dict, uint32 count)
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
		dist_mult(a)[pos] = mult_add(dist_mult(a)[pos], count);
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
	uint32 count;
} DistItem;

static int
u32_cmp(const void *a, const void *b)
{
	const DistItem *x = a,
				   *y = b;

	return (x->value > y->value) - (x->value < y->value);
}

void
sift_preagg_set_begin(SiftPreaggSetWriter *w, SiftPartBuf *dist)
{
	*w = (SiftPreaggSetWriter) {.dist = dist,.ref = {.off = (uint32) dist->len},.all_one = true};
}

static void
set_flush_mult(SiftPreaggSetWriter *w)
{
	sift_part_buf_append(w->dist, &w->mbits, 1);
	w->mbits = 0;
}

void
sift_preagg_set_put(SiftPreaggSetWriter *w, int64 value, uint32 mult)
{
	const uint32 i = w->i++;

	Assert((i == 0 || value > w->last) && mult != 0);
	if (w->pass == 0)
	{
		w->delta_bytes += sift_varint_len(i == 0 ? sift_zigzag(value) : (uint64) value - (uint64) w->last);
		w->mult_bytes += mult == SIFT_PDIST_MULT_SAT ? 0 : sift_varint_len(mult);
		w->all_one &= mult == 1;
		w->saturated |= mult == SIFT_PDIST_MULT_SAT;
		w->first_mult = i == 0 ? mult : w->first_mult;
		w->n++;
	}
	else if (w->pass == 1)
	{
		if (w->fixed)
			sift_part_buf_append(w->dist, &value, sizeof(value));
		else
			sift_pag_put_varint(w->dist, i == 0 ? sift_zigzag(value) : (uint64) value - (uint64) w->last);
		if (w->ref.mode == SIFT_PDIST_I64_COUNTED)
			sift_pag_put_varint(w->dist, mult);
	}
	else
	{
		w->mbits |= (uint8) (Min(mult, 3) << ((i & 3) * 2));
		if ((i & 3) == 3)
			set_flush_mult(w);
	}
	w->first = i == 0 ? value : w->first;
	w->last = value;
}

static bool
set_finish(SiftPreaggSetWriter *w, uint8 mode)
{
	SIFT_INVARIANT(w->dist->len - w->ref.off <= UINT16_MAX, "preagg distinct set length fits uint16");
	w->ref.mode = mode;
	w->ref.len = (uint16) (w->dist->len - w->ref.off);
	return false;
}

bool
sift_preagg_set_next_pass(SiftPreaggSetWriter *w)
{
	const uint32 fixed_bytes = w->n * (uint32) sizeof(int64);
	const bool	two_bit = w->saturated || w->all_one;
	const uint32 nmult = w->all_one ? 0 : two_bit ? (w->n + 3) / 4 : w->mult_bytes;
	uint8		hdr;

	w->i = 0;
	if (w->pass == 2)
	{
		if ((w->n & 3) != 0)
			set_flush_mult(w);
		return set_finish(w, SIFT_PDIST_I64_DELTA_C);
	}
	if (w->pass == 1)
	{
		w->pass = 2;
		return (w->ref.mode == SIFT_PDIST_I64_DELTA_C && nmult != 0) || set_finish(w, w->ref.mode);
	}
	if (w->n == 0)
		return set_finish(w, SIFT_PDIST_EMPTY);
	if (w->n == 1 && w->first >= INT32_MIN && w->first <= INT32_MAX && (w->first_mult <= 2 || w->saturated))
	{
		w->ref = (SiftPreaggDistRef) {.off = (uint32) (int32) w->first,.mode = SIFT_PDIST_INLINE_I64,.count = (uint8) Min(w->first_mult, 3)};
		return false;
	}
	w->fixed = fixed_bytes < w->delta_bytes;
	if (1 + (w->n > 63 ? sift_varint_len(w->n) : 0) + (uint64) Min(fixed_bytes, w->delta_bytes) + nmult > UINT16_MAX)
		return set_finish(w, SIFT_PDIST_OVERFLOW);
	w->ref.mode = two_bit ? SIFT_PDIST_I64_DELTA_C : SIFT_PDIST_I64_COUNTED;
	hdr = (w->all_one ? SIFT_PDIST_C_ALL_ONE : 0) | (w->fixed ? SIFT_PDIST_C_FIXED : 0) | (uint8) (w->n <= 63 ? (w->n << 2) : 0);
	sift_part_buf_append(w->dist, &hdr, 1);
	if (w->n > 63)
		sift_pag_put_varint(w->dist, w->n);
	w->ref.count = (uint8) (w->n <= 255 ? w->n : 0);
	w->pass = 1;
	return true;
}

static void
write_int_set(SiftPartBuf *dist, const SiftPreaggDistinct *a, SiftPreaggDistRef *ref)
{
	DistItem	small_items[SIFT_PAG_DIST_LIST_MAX];
	DistItem   *items = a->n <= SIFT_PAG_DIST_LIST_MAX ? small_items : palloc_array(DistItem, a->n);
	SiftPreaggSetWriter w;

	for (uint32 i = 0; i < a->n; i++)
		items[i] = (DistItem) {a->vals[i], dist_mult(a)[i]};
	if (a->n > 1)
		qsort(items, a->n, sizeof(*items), u32_cmp);
	sift_preagg_set_begin(&w, dist);
	do
		for (uint32 i = 0; i < a->n; i++)
			sift_preagg_set_put(&w, items[i].value, items[i].count);
	while (sift_preagg_set_next_pass(&w));
	*ref = w.ref;
	if (items != small_items)
		pfree(items);
}

/* One pass of the retraction below through the writer */
static bool
put_retracted(SiftPreaggSetWriter *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken, uint32 ntaken, bool *saturated)
{
	SiftPreaggDistIter it;
	uint32		t = 0;
	int64		v;
	uint32		m;

	if (!sift_preagg_dist_iter_init(&it, ref, bytes))
		return false;
	while (sift_preagg_dist_iter_next(&it, &v, &m))
	{
		uint32		k = 0;

		for (; t < ntaken && taken[t] == v; t++)
			k++;
		if (m == SIFT_PDIST_MULT_SAT && k > 0)
		{
			*saturated = true;
			if (k > 2)
				return false;
		}
		else if (k > m)
			return false;
		else
			m -= k;
		if (m != 0)
			sift_preagg_set_put(out, v, m);
	}
	return !it.bad && t == ntaken;
}

bool
sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken, uint32 ntaken,
							 SiftPreaggDistRef *kept, bool *saturated)
{
	SiftPreaggSetWriter w;

	sift_preagg_set_begin(&w, out);
	do
		if (!put_retracted(&w, ref, bytes, taken, ntaken, saturated))
			return false;
	while (sift_preagg_set_next_pass(&w));
	*kept = w.ref;
	return true;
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
	else
	{
		write_int_set(dist, a, &ref);
		return ref;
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
