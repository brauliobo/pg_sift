/*
 * col/f2/pred/ext.c - lower(col) LIKE 'prefix%' and lower(col) = 'lit' on a string, && and @> on the stored image of an array (col/f2/pred/ext.h).
 *
 * The arrays are read by the walk of their images (col/arr_img.h).
 *
 * check-memory: allow-allocs every array here follows the elements of one array constant of the statement
 */
#include "core/host.h"

#include "col/arr_img.h"
#include "col/f2/pred/ext.h"

/* ---- lower(col) LIKE 'prefix%' ---- */

bool
sift_f2_iprefix_has_ik(const uint8 *pat, uint32 plen)
{
	for (uint32 i = 0; i < plen; i++)
		if (pat[i] == 'i' || pat[i] == 'k')
			return true;
	return false;
}

SiftLikeVerdict
sift_f2_iprefix_test(const char *s, uint32 len, const uint8 *pat, uint32 plen, bool exact_eq, bool has_ik)
{
	const uint8 *b = (const uint8 *) s;

	if (len < plen)
		return SIFT_LIKE_NO;
	if (exact_eq && len > plen)
		return has_ik && sift_like_has_high(b, len) ? SIFT_LIKE_MAYBE : SIFT_LIKE_NO;
	for (uint32 i = 0; i < plen; i++)
	{
		uint8		c = b[i] >= 'A' && b[i] <= 'Z' ? b[i] | 0x20 : b[i];

		if (c != pat[i])
			return has_ik && sift_like_has_high(b, Min(len, plen * 3)) ? SIFT_LIKE_MAYBE : SIFT_LIKE_NO;
	}
	return SIFT_LIKE_YES;
}

uint32
sift_f2_iprefix_dict(uint32 n, const uint32 *off, const uint8 *bytes, const uint8 *pat, uint32 plen, bool exact_eq, uint64 *yes, uint64 *maybe)
{
	bool		has_ik = sift_f2_iprefix_has_ik(pat, plen);
	uint32		nw = (n + 63) / 64,
				found = 0;

	memset(yes, 0, nw * sizeof(uint64));
	memset(maybe, 0, nw * sizeof(uint64));
	for (uint32 c = 0; c < n; c++)
	{
		SiftLikeVerdict v = sift_f2_iprefix_test((const char *) bytes + off[c], off[c + 1] - off[c], pat, plen, exact_eq, has_ik);

		if (v != SIFT_LIKE_NO)
		{
			(v == SIFT_LIKE_YES ? yes : maybe)[c >> 6] |= UINT64CONST(1) << (c & 63);
			found++;
		}
	}
	return found;
}

/* ---- lower(col) IN ('a', 'b', ...) ---- */

#define IIN_HASH_MIN	8

struct SiftIinSet
{
	bool		has_high;
	uint32		n;
	const uint8 **ptr;
	uint32	   *len;
	uint32		min_len;
	uint32		max_len;
	uint64		len_mask;
	bool		has_long;
	uint32		nslots;
	uint32	   *slots;
};

static bool
iin_has_upper(const uint8 *s, uint32 len)
{
	for (uint32 i = 0; i < len; i++)
		if (s[i] >= 'A' && s[i] <= 'Z')
			return true;
	return false;
}

static uint64
iin_hash(const uint8 *p, uint32 len)
{
	uint64		h = UINT64CONST(0xcbf29ce484222325);

	for (uint32 i = 0; i < len; i++)
		h = (h ^ p[i]) * UINT64CONST(0x100000001b3);
	return h;
}

static bool
iin_len_ok(const SiftIinSet *set, uint32 len)
{
	if (len < set->min_len || len > set->max_len)
		return false;
	return len < 64 ? ((set->len_mask >> len) & 1) != 0 : set->has_long;
}

static bool
iin_set_has(const SiftIinSet *set, const uint8 *s, uint32 len)
{
	if (set->nslots == 0)
	{
		for (uint32 i = 0; i < set->n; i++)
			if (set->len[i] == len && (len == 0 || memcmp(set->ptr[i], s, len) == 0))
				return true;
		return false;
	}
	for (uint32 slot = (uint32) iin_hash(s, len) & (set->nslots - 1); set->slots[slot] != 0; slot = (slot + 1) & (set->nslots - 1))
	{
		uint32		idx = set->slots[slot] - 1;

		if (set->len[idx] == len && (len == 0 || memcmp(set->ptr[idx], s, len) == 0))
			return true;
	}
	return false;
}

static void
iin_set_add(SiftIinSet *set, const uint8 *s, uint32 len)
{
	if (iin_set_has(set, s, len))
		return;
	set->ptr[set->n] = s;
	set->len[set->n] = len;
	set->min_len = Min(set->min_len, len);
	set->max_len = Max(set->max_len, len);
	if (len < 64)
		set->len_mask |= UINT64CONST(1) << len;
	else
		set->has_long = true;
	set->n++;
	if (set->nslots != 0)
	{
		uint32		slot = (uint32) iin_hash(s, len) & (set->nslots - 1);

		while (set->slots[slot] != 0)
			slot = (slot + 1) & (set->nslots - 1);
		set->slots[slot] = set->n;
	}
}

SiftIinSet *
sift_f2_iin_set_new(const SiftColPred *p)
{
	SiftIinSet *set = palloc0(sizeof(SiftIinSet));
	int			n = Max(p->nvals, 1);

	set->min_len = UINT32_MAX;
	for (int j = 0; j < p->nvals; j++)
		if (!p->vals[j].isnull && sift_like_has_high((const uint8 *) p->vals[j].v.s, p->vals[j].len))
		{
			set->has_high = true;
			return set;
		}
	set->ptr = palloc(n * sizeof(uint8 *));
	set->len = palloc(n * sizeof(uint32));
	if (p->nvals > IIN_HASH_MIN)
	{
		set->nslots = 32;
		while (set->nslots < 2 * (uint32) p->nvals)
			set->nslots *= 2;
		set->slots = palloc0(set->nslots * sizeof(uint32));
	}
	for (int j = 0; j < p->nvals; j++)
		if (!p->vals[j].isnull && !iin_has_upper((const uint8 *) p->vals[j].v.s, p->vals[j].len))
			iin_set_add(set, (const uint8 *) p->vals[j].v.s, p->vals[j].len);
	return set;
}

void
sift_f2_iin_set_free(SiftIinSet *set)
{
	if (set == NULL)
		return;
	if (set->ptr != NULL)
		pfree(set->ptr);
	if (set->len != NULL)
		pfree(set->len);
	if (set->slots != NULL)
		pfree(set->slots);
	pfree(set);
}

static bool
iin_fold_match(const SiftIinSet *set, const uint8 *s, uint32 len, uint8 *scratch, uint32 scratch_cap)
{
	uint8	   *folded;
	bool		hit;

	if (len == 0)
		return iin_set_has(set, s, 0);
	folded = len <= scratch_cap ? scratch : palloc(len);
	(void) sift_like_fold_ascii(s, folded, len);
	hit = iin_set_has(set, folded, len);
	if (folded != scratch)
		pfree(folded);
	return hit;
}

SiftLikeVerdict
sift_f2_iin_test(const SiftIinSet *set, const char *s, uint32 len)
{
	uint8		buf[4096];

	if (set->has_high || (len > 0 && sift_like_has_high((const uint8 *) s, len)))
		return SIFT_LIKE_MAYBE;
	if (set->n == 0 || !iin_len_ok(set, len))
		return SIFT_LIKE_NO;
	return iin_fold_match(set, (const uint8 *) s, len, buf, sizeof(buf)) ? SIFT_LIKE_YES : SIFT_LIKE_NO;
}

uint32
sift_f2_iin_dict(const SiftColPred *p, uint32 n, const uint32 *off, const uint8 *bytes, uint64 *yes, uint64 *maybe)
{
	uint32		nw = (n + 63) / 64,
				found = 0;
	SiftIinSet *set = sift_f2_iin_set_new(p);
	size_t		total = n > 0 ? off[n] : 0;
	uint8		fold_buf[4096];

	memset(yes, 0, nw * sizeof(uint64));
	memset(maybe, 0, nw * sizeof(uint64));
	if (set->has_high)
	{
		if (n >= 64)
			memset(maybe, 0xFF, (n / 64) * sizeof(uint64));
		if (n & 63)
			maybe[n >> 6] = (UINT64CONST(1) << (n & 63)) - 1;
		sift_f2_iin_set_free(set);
		return n;
	}
	if (set->n == 0)
	{
		sift_f2_iin_set_free(set);
		return 0;
	}
	if (total > 0 && sift_like_has_high(bytes, total))
	{
		for (uint32 c = 0; c < n; c++)
		{
			uint32		elen = off[c + 1] - off[c];
			const uint8 *s = bytes + off[c];

			if (elen > 0 && sift_like_has_high(s, elen))
			{
				maybe[c >> 6] |= UINT64CONST(1) << (c & 63);
				found++;
			}
			else if (iin_len_ok(set, elen) && iin_fold_match(set, s, elen, fold_buf, sizeof(fold_buf)))
			{
				yes[c >> 6] |= UINT64CONST(1) << (c & 63);
				found++;
			}
		}
		sift_f2_iin_set_free(set);
		return found;
	}
	for (uint32 c = 0; c < n;)
	{
		uint32		start_off = off[c],
					elen0 = off[c + 1] - start_off;

		if (elen0 > sizeof(fold_buf))
		{
			if (iin_len_ok(set, elen0) && iin_fold_match(set, bytes + start_off, elen0, fold_buf, sizeof(fold_buf)))
			{
				yes[c >> 6] |= UINT64CONST(1) << (c & 63);
				found++;
			}
			c++;
			continue;
		}
		uint32		end = c + 1;

		while (end < n && off[end + 1] - start_off <= sizeof(fold_buf))
			end++;
		if (off[end] > start_off)
			(void) sift_like_fold_ascii(bytes + start_off, fold_buf, off[end] - start_off);
		for (uint32 k = c; k < end; k++)
		{
			uint32		elen = off[k + 1] - off[k];

			if (iin_len_ok(set, elen) && iin_set_has(set, fold_buf + (off[k] - start_off), elen))
			{
				yes[k >> 6] |= UINT64CONST(1) << (k & 63);
				found++;
			}
		}
		c = end;
	}
	sift_f2_iin_set_free(set);
	return found;
}

/* ---- the right hand side of && and @> ---- */

static uint64
elem_hash(const uint8 *p, uint32 len)
{
	uint64		h = UINT64CONST(0xcbf29ce484222325);

	for (uint32 i = 0; i < len; i++)
		h = (h ^ p[i]) * UINT64CONST(0x100000001b3);
	return h;
}

static uint64
int_hash(int64 v)
{
	return ((uint64) v ^ ((uint64) v >> 32)) * UINT64CONST(0x9E3779B97F4A7C15);
}

static bool
elem_equal(const SiftArrQuery *q, uint32 i, const uint8 *p, uint32 len, int64 v)
{
	return q->kind == SIFT_ARR_TEXT ? q->len[i] == len && memcmp(q->ptr[i], p, len) == 0 : q->ival[i] == v;
}

static uint64
query_hash(const SiftArrQuery *q, uint32 i)
{
	return q->kind == SIFT_ARR_TEXT ? elem_hash(q->ptr[i], q->len[i]) : int_hash(q->ival[i]);
}

/* The index of the element equal to the probe, -1 for none */
static int
query_find(const SiftArrQuery *q, const uint8 *p, uint32 len, int64 v)
{
	if (q->nslots == 0)
	{
		for (uint32 i = 0; i < q->n; i++)
			if (elem_equal(q, i, p, len, v))
				return (int) i;
		return -1;
	}
	for (uint32 s = (uint32) (q->kind == SIFT_ARR_TEXT ? elem_hash(p, len) : int_hash(v)) & (q->nslots - 1); q->slot[s] != 0; s = (s + 1) & (q->nslots - 1))
		if (elem_equal(q, (uint32) q->slot[s] - 1, p, len, v))
			return q->slot[s] - 1;
	return -1;
}

static void
query_add(SiftArrQuery *q, const uint8 *p, uint32 len, int64 v)
{
	if (query_find(q, p, len, v) >= 0)
		return;
	if (q->kind == SIFT_ARR_TEXT)
	{
		q->ptr[q->n] = p;
		q->len[q->n] = len;
	}
	else
		q->ival[q->n] = v;
	q->n++;
	if (q->nslots != 0)
	{
		uint32		s = (uint32) query_hash(q, q->n - 1) & (q->nslots - 1);

		while (q->slot[s] != 0)
			s = (s + 1) & (q->nslots - 1);
		q->slot[s] = (int32) q->n;
	}
}

static SiftArrQuery *
query_new(SiftArrKind kind, int n)
{
	SiftArrQuery *q = palloc0(sizeof(SiftArrQuery));

	q->kind = kind;
	if (kind == SIFT_ARR_TEXT)
	{
		q->ptr = palloc(Max(n, 1) * sizeof(uint8 *));
		q->len = palloc(Max(n, 1) * sizeof(uint32));
	}
	else
		q->ival = palloc(Max(n, 1) * sizeof(int64));
	q->seen = palloc0(Max(n, 1) * sizeof(uint32));
	if (n > SIFT_ARRQ_LINEAR)
	{
		q->nslots = 32;
		while (q->nslots < 2 * (uint32) n)
			q->nslots *= 2;
		q->slot = palloc0(q->nslots * sizeof(int32));
	}
	return q;
}

SiftArrQuery *
sift_arr_query_text(const uint8 *const *elem, const uint32 *len, const bool *isnull, int n)
{
	SiftArrQuery *q = query_new(SIFT_ARR_TEXT, n);

	for (int i = 0; i < n; i++)
		if (isnull != NULL && isnull[i])
			q->has_null = true;
		else
			query_add(q, elem[i], len[i], 0);
	return q;
}

SiftArrQuery *
sift_arr_query_int(SiftArrKind kind, const int64 *val, const bool *isnull, int n)
{
	SiftArrQuery *q = query_new(kind, n);

	for (int i = 0; i < n; i++)
		if (isnull != NULL && isnull[i])
			q->has_null = true;
		else
			query_add(q, NULL, 0, val[i]);
	return q;
}

void
sift_arr_query_free(SiftArrQuery *q)
{
	if (q->ptr)
		pfree(q->ptr);
	if (q->len)
		pfree(q->len);
	if (q->ival)
		pfree(q->ival);
	if (q->slot)
		pfree(q->slot);
	pfree(q->seen);
	pfree(q);
}

SiftLikeVerdict
sift_f2_arr_match(SiftArrQuery *q, const uint8 *img, uint32 img_len, bool contains)
{
	SiftArrImg	a;
	SiftArrStep step;
	uint32		hits = 0,
				elen = 0;
	const uint8 *ep = NULL;
	int64		ev = 0;

	if (!sift_arr_img_open(&a, q->kind, img, img_len) || (contains && q->has_null))
		return SIFT_LIKE_MAYBE;
	if (contains && q->n == 0)
		return SIFT_LIKE_YES;
	if (a.nitems == 0 || q->n == 0)
		return SIFT_LIKE_NO;
	if (++q->gen == 0)
	{
		memset(q->seen, 0, q->n * sizeof(uint32));
		q->gen = 1;
	}
	while ((step = sift_arr_img_next(&a, &ep, &elen, &ev)) > SIFT_ARR_END)
	{
		int			hit = step == SIFT_ARR_VALUE ? query_find(q, ep, elen, ev) : -1;

		if (hit < 0)
			continue;
		if (!contains)
			return SIFT_LIKE_YES;
		if (q->seen[hit] != q->gen)
		{
			q->seen[hit] = q->gen;
			if (++hits == q->n)
				return SIFT_LIKE_YES;
		}
	}
	return step == SIFT_ARR_BAD ? SIFT_LIKE_MAYBE : SIFT_LIKE_NO;
}
