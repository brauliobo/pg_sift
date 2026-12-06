/*
 * core/range.c - bounds and ranges of the key of a partition (core/range.h)
 */
#include <string.h>

#include "core/host.h"
#include "core/range.h"

/*
 * A column that sorts its NULLs last (the default) has TAG_VALUE and TAG_NULL, one that sorts them first TAG_VALUE_NF and TAG_NULL_FIRST: in either pair the tags are in the order of the
 * column, and a key column has the same pair in every bound, so tags of the two pairs are never compared. The bytes of a descending integer are those of its complement.
 */
enum
{
	TAG_VALUE = 1,				/* followed by the 8 bytes of the integer, big-endian, sign bit flipped */
	TAG_NULL = 2,				/* alone: NULL sorts after every integer */
	TAG_TID = 3,				/* followed by the 6 bytes of the address, big-endian: after every component */
	TAG_NULL_FIRST = 4,			/* alone: NULL sorts before every integer */
	TAG_VALUE_NF = 5			/* as TAG_VALUE, in a column whose NULLs come first */
};

#define VALUE_BYTES 8
#define TID_BYTES	6

static bool
is_value(uint8_t tag)
{
	return tag == TAG_VALUE || tag == TAG_VALUE_NF;
}

static bool
is_null(uint8_t tag)
{
	return tag == TAG_NULL || tag == TAG_NULL_FIRST;
}

static uint32_t
elem_bytes(uint8_t tag)
{
	return is_value(tag) ? VALUE_BYTES : tag == TAG_TID ? TID_BYTES : 0;
}

void
sift_bound_clear(SiftBound *b)
{
	b->len = 0;
	b->ncomp = 0;
}

static bool
has_tid(const SiftBound *b)
{
	uint32_t	at = 0;

	while (at < b->len)
	{
		if (b->bytes[at] == TAG_TID)
			return true;
		at += 1 + elem_bytes(b->bytes[at]);
	}
	return false;
}

static void
put_be(uint8_t *dst, uint64_t v, uint32_t n)
{
	for (uint32_t i = 0; i < n; i++)
		dst[i] = (uint8_t) (v >> (8 * (n - 1 - i)));
}

bool
sift_bound_push_key_i64(SiftBound *b, int64_t v, unsigned flags)
{
	if (b->ncomp >= SIFT_BOUND_COMPS || has_tid(b))
		return false;
	b->bytes[b->len++] = (flags & SIFT_KEY_NULLS_FIRST) ? TAG_VALUE_NF : TAG_VALUE;
	put_be(&b->bytes[b->len], (uint64_t) ((flags & SIFT_KEY_DESC) ? ~v : v) ^ (UINT64_C(1) << 63), VALUE_BYTES);
	b->len += VALUE_BYTES;
	b->ncomp++;
	return true;
}

bool
sift_bound_push_key_null(SiftBound *b, unsigned flags)
{
	if (b->ncomp >= SIFT_BOUND_COMPS || has_tid(b))
		return false;
	b->bytes[b->len++] = (flags & SIFT_KEY_NULLS_FIRST) ? TAG_NULL_FIRST : TAG_NULL;
	b->ncomp++;
	return true;
}

bool
sift_bound_push_i64(SiftBound *b, int64_t v)
{
	return sift_bound_push_key_i64(b, v, 0);
}

bool
sift_bound_push_null(SiftBound *b)
{
	return sift_bound_push_key_null(b, 0);
}

bool
sift_bound_push_tid(SiftBound *b, uint64_t tid)
{
	if (tid > SIFT_BOUND_TID_MAX || has_tid(b))
		return false;
	b->bytes[b->len++] = TAG_TID;
	put_be(&b->bytes[b->len], tid, TID_BYTES);
	b->len += TID_BYTES;
	return true;
}

bool
sift_bound_set_tid(SiftBound *b, uint64_t tid)
{
	uint32_t	at = 0;

	if (tid > SIFT_BOUND_TID_MAX)
		return false;
	while (at < b->len && b->bytes[at] != TAG_TID)
		at += 1 + elem_bytes(b->bytes[at]);
	if (at >= b->len)
		return false;
	put_be(&b->bytes[at + 1], tid, TID_BYTES);
	return true;
}

void
sift_bound_pack(const SiftBound *b, uint8_t *out)
{
	memcpy(out, b->bytes, b->len);
	memset(out + b->len, 0, SIFT_BOUND_BYTES - b->len);
}

bool
sift_bound_unpack(const uint8_t *in, SiftBound *b)
{
	uint32_t	at = 0;

	sift_bound_clear(b);
	while (at < SIFT_BOUND_PAYLOAD && in[at] != 0)
	{
		uint8_t		tag = in[at];
		uint32_t	n = 1 + elem_bytes(tag);

		if (tag > TAG_VALUE_NF || at + n > SIFT_BOUND_PAYLOAD || (tag == TAG_TID ? has_tid(b) : b->ncomp >= SIFT_BOUND_COMPS || has_tid(b)))
			return false;
		memcpy(&b->bytes[at], &in[at], n);
		at += n;
		b->len = (uint8_t) at;
		if (tag != TAG_TID)
			b->ncomp++;
	}
	for (uint32_t i = at; i < SIFT_BOUND_BYTES; i++)
		if (in[i] != 0)
			return false;
	return true;
}

SiftComp
sift_bound_comp(const SiftBound *b, uint32_t i, int64_t *v)
{
	uint32_t	at = 0;

	for (uint32_t c = 0; at < b->len && b->bytes[at] != TAG_TID; c++)
	{
		uint8_t		tag = b->bytes[at];

		if (c == i)
		{
			uint64_t	u = 0;

			if (is_null(tag))
				return SIFT_COMP_NULL;
			for (uint32_t k = 0; k < VALUE_BYTES; k++)
				u = u << 8 | b->bytes[at + 1 + k];
			*v = (int64_t) (u ^ (UINT64_C(1) << 63));
			return SIFT_COMP_VALUE;
		}
		at += 1 + elem_bytes(tag);
	}
	return SIFT_COMP_NONE;
}

bool
sift_bound_tid(const SiftBound *b, uint64_t *tid)
{
	uint32_t	at = 0;

	while (at < b->len && b->bytes[at] != TAG_TID)
		at += 1 + elem_bytes(b->bytes[at]);
	if (at >= b->len)
		return false;
	*tid = 0;
	for (uint32_t k = 0; k < TID_BYTES; k++)
		*tid = *tid << 8 | b->bytes[at + 1 + k];
	return true;
}

int
sift_bound_cmp(const SiftBound *a, const SiftBound *b)
{
	uint32_t	n = a->len < b->len ? a->len : b->len;
	int			c = memcmp(a->bytes, b->bytes, n);

	return c != 0 ? c : (int) a->len - (int) b->len;
}

uint32_t
sift_bound_depth(const SiftBound *a, const SiftBound *b)
{
	uint32_t	at = 0,
				depth = 0;

	while (at < a->len && at < b->len && a->bytes[at] != TAG_TID && b->bytes[at] != TAG_TID)
	{
		uint32_t	n = 1 + elem_bytes(a->bytes[at]);

		if (a->bytes[at] != b->bytes[at] || at + n > b->len || memcmp(&a->bytes[at], &b->bytes[at], n) != 0)
			break;
		at += n;
		depth++;
	}
	return depth;
}

/* The offset of the last element of a bound of at least one */
static uint32_t
last_elem(const SiftBound *b)
{
	uint32_t	at = 0,
				last = 0;

	while (at < b->len)
	{
		last = at;
		at += 1 + elem_bytes(b->bytes[at]);
	}
	return last;
}

/* Add one to the n big-endian bytes; false when they were all 0xFF (they are then all zero) */
static bool
increment_be(uint8_t *p, uint32_t n)
{
	for (uint32_t i = n; i > 0; i--)
		if (++p[i - 1] != 0)
			return true;
	return false;
}

bool
sift_bound_prefix_next(const SiftBound *p, SiftBound *out)
{
	*out = *p;
	while (out->len > 0)
	{
		uint32_t	at = last_elem(out);
		uint8_t		tag = out->bytes[at];

		if (tag == TAG_NULL_FIRST)
		{
			out->bytes[at] = TAG_VALUE_NF;
			out->bytes[out->len++] = 0;
			memset(&out->bytes[out->len], 0, VALUE_BYTES - 1);
			out->len += VALUE_BYTES - 1;
			return true;
		}
		if (tag == TAG_NULL)
		{
			out->len = (uint8_t) at;
			out->ncomp--;
			continue;
		}
		if (increment_be(&out->bytes[at + 1], elem_bytes(tag)))
			return true;
		out->len = (uint8_t) at;
		if (tag == TAG_TID || tag == TAG_VALUE_NF)
		{
			out->ncomp -= tag == TAG_VALUE_NF;
			continue;
		}
		out->bytes[out->len++] = TAG_NULL;
		return true;
	}
	sift_bound_clear(out);
	return false;
}

static bool
sift_range_unbounded_hi(const SiftRange *r)
{
	return r->hi.len == 0;
}

static bool
starts_below_end(const SiftBound *lo, const SiftRange *r)
{
	return sift_range_unbounded_hi(r) || sift_bound_cmp(lo, &r->hi) < 0;
}

bool
sift_range_overlap(const SiftRange *a, const SiftRange *b)
{
	return starts_below_end(&a->lo, a) && starts_below_end(&b->lo, b) && starts_below_end(&a->lo, b) && starts_below_end(&b->lo, a);
}

bool
sift_range_contains(const SiftRange *r, const SiftBound *key)
{
	return sift_bound_cmp(&r->lo, key) <= 0 && starts_below_end(key, r);
}

bool
sift_range_meets_prefix(const SiftRange *r, const SiftBound *prefix)
{
	SiftRange	keys = {.lo = *prefix};

	sift_bound_prefix_next(prefix, &keys.hi);
	return sift_range_overlap(r, &keys);
}

/* The number of the n ascending lower bounds that are below the key (strictly), or at or below it with inclusive */
static uint32_t
count_below(const void *refs, SiftBoundAt at, uint32_t n, const SiftBound *key, bool inclusive)
{
	uint32_t	lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32_t	mid = lo + (hi - lo) / 2;
		int			c = sift_bound_cmp(at(refs, mid), key);

		if (c < 0 || (inclusive && c == 0))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* The lowest key of the index with the prefix: the prefix, then the least integer in each component it lacks and the address 0 */
static SiftBound
lowest_with_prefix(const SiftBound *prefix, uint32_t ncomp)
{
	SiftBound	low = *prefix;

	if (has_tid(&low))
		return low;
	while (low.ncomp < ncomp)
		sift_bound_push_i64(&low, INT64_MIN);
	sift_bound_push_tid(&low, 0);
	return low;
}

bool
sift_key_range_equal(const SiftKeyRange *a, const SiftKeyRange *b)
{
	return a->shared == b->shared && sift_bound_cmp(&a->keys.lo, &b->keys.lo) == 0 && sift_bound_cmp(&a->keys.hi, &b->keys.hi) == 0;
}

void
sift_prefix_range(const SiftBound *prefix, uint32_t ncomp, SiftRange *out)
{
	out->lo = lowest_with_prefix(prefix, ncomp);
	if (!sift_bound_prefix_next(prefix, &out->hi))
		sift_bound_clear(&out->hi);
}

void
sift_range_span(const void *refs, SiftBoundAt at, uint32_t n, const SiftRange *keys, bool shared, uint32_t *first, uint32_t *last)
{
	uint32_t	upto = count_below(refs, at, n, &keys->lo, !shared);

	*first = upto > 0 ? upto - 1 : 0;
	*last = sift_range_unbounded_hi(keys) ? n : count_below(refs, at, n, &keys->hi, false);
	*last = Max(*last, *first);
}

/* The number of the first c candidates (ascending by their hi) whose hi is below lo */
static uint32_t
count_hi_below(const SiftRange *r, const uint32_t *cand, uint32_t c, const SiftBound *lo)
{
	uint32_t	a = 0,
				b = c;

	while (a < b)
	{
		uint32_t	mid = a + (b - a) / 2;

		if (sift_bound_cmp(&r[cand[mid]].hi, lo) < 0)
			a = mid + 1;
		else
			b = mid;
	}
	return a;
}

typedef struct ByHi
{
	const SiftBound *hi;
	uint32_t	i;
} ByHi;

static int
cmp_by_hi(const void *a, const void *b)
{
	const ByHi *x = a,
			   *y = b;
	int			c = sift_bound_cmp(x->hi, y->hi);

	return c != 0 ? c : (x->i > y->i) - (x->i < y->i);
}

#define SORT_BY_INSERTION_MAX	16

/* The indexes of r by the end of the range, equal ends in the order of r: an insertion for the few, a sort for the many */
static void
sort_by_hi(const SiftRange *r, uint32_t n, uint32_t *cand)
{
	ByHi	   *item;

	if (n <= SORT_BY_INSERTION_MAX)
	{
		for (uint32_t i = 0, k; i < n; i++)
		{
			for (k = i; k > 0 && sift_bound_cmp(&r[cand[k - 1]].hi, &r[i].hi) > 0; k--)
				cand[k] = cand[k - 1];
			cand[k] = i;
		}
		return;
	}
	item = palloc(n * sizeof(ByHi));
	for (uint32_t i = 0; i < n; i++)
		item[i] = (ByHi) {&r[i].hi, i};
	qsort(item, n, sizeof(ByHi), cmp_by_hi);
	for (uint32_t i = 0; i < n; i++)
		cand[i] = item[i].i;
	pfree(item);
}

uint32_t
sift_range_apart(const SiftRange *r, const uint64_t *weight, uint32_t n, uint32_t *out)
{
	uint32_t   *cand = palloc((n + 1) * sizeof(uint32_t)),
			   *before = palloc((n + 1) * sizeof(uint32_t));
	uint64_t   *best = palloc0((n + 1) * sizeof(uint64_t));
	bool	   *used = palloc((n + 1) * sizeof(bool));
	uint32_t	np = 0;

	sort_by_hi(r, n, cand);
	for (uint32_t c = 0; c < n; c++)
	{
		before[c] = count_hi_below(r, cand, c, &r[cand[c]].lo);
		used[c] = best[before[c]] + weight[cand[c]] > best[c];
		best[c + 1] = used[c] ? best[before[c]] + weight[cand[c]] : best[c];
	}
	for (uint32_t c = n; c > 0;)
	{
		if (!used[c - 1])
			c--;
		else
		{
			out[np++] = cand[c - 1];
			c = before[c - 1];
		}
	}
	for (uint32_t k = 0; k < np / 2; k++)
	{
		uint32_t	t = out[k];

		out[k] = out[np - 1 - k];
		out[np - 1 - k] = t;
	}
	pfree(cand);
	pfree(before);
	pfree(best);
	pfree(used);
	return np;
}
