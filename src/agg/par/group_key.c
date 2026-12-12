/*
 * agg/par/group_key.c - the key of the groups of agg/par/group.h in a slot, a record and a row (agg/par/group_key.h). Nothing here calls the server: the memory is the arena of a table.
 */
#include "postgres.h"

#include "agg/par/group_key.h"
#include "agg/fsum.h"
#include "agg/kern/int.h"
#include "core/limits.h"

#define ROWS_HALF_SLOT_MAX	(UINT64CONST(1) << 31)

static inline uint32
pad8(uint32 len)
{
	return len == SIFT_STR_NULL ? 0 : (len + 7) & ~7u;
}

bool
pgk_layout(SiftCompact *proto, const SiftParGroupSpec *sp, uint64 rows_bound)
{
	const bool	alone = sp->nk == 1 && sp->strs == 1 && sp->nsum == 0 && rows_bound < ROWS_HALF_SLOT_MAX;
	const bool	key1_u32 = sp->key1_u32 || (sp->nk == 2 && sift_par_group_is_str(sp, 1));

	*proto = (SiftCompact) {.kw = sp->nk,.strk = alone ? 0 : -1,.nsum = sp->nsum};
	return cmp_layout(proto, key1_u32 && rows_bound < ROWS_HALF_SLOT_MAX, 1 + SIFT_PAR_GROUP_KEY_WORDS + SIFT_PAR_GROUP_MAX_SUM);
}

bool
sift_par_group_spec_holds(const SiftParGroupSpec *sp)
{
	const int	nkeys = sp->nk - sp->has_knulls;
	const uint64 mm = sift_par_group_minmax_mask(sp);

	return nkeys >= 1 && nkeys <= sift_limit(par_group_keys, SIFT_PAR_GROUP_MAX_KEYS) && ((uint64) sp->strs >> nkeys) == 0 &&
		sp->nsum <= sift_limit(par_group_sums, SIFT_PAR_GROUP_MAX_SUM) &&
		(sp->float_sums & sp->wide_sums) == 0 && ((sp->float_sums | sp->wide_sums) & mm) == 0 &&
		(sp->min_i64 & sp->max_i64) == 0 && ((sp->min_i64 | sp->max_i64) & (sp->min_f64 | sp->max_f64)) == 0 &&
		(sp->min_f64 & sp->max_f64) == 0 && sp->topk <= SIFT_PAR_GROUP_TOPK_MAX &&
		(sp->order <= sp->nsum || sp->order == SIFT_PAR_GROUP_BY_KEY);
}

void
pgk_slot_row(const SiftCompact *c, const SiftParGroupSpec *sp, const uint64 *s, SiftParGroupRow *r)
{
	*r = (SiftParGroupRow) {0};
	if (c->strm && s == c->null_group)
		r->str[0].len = SIFT_STR_NULL;
	else if (c->strm)
	{
		const char *p;

		sstr_slot_str(c, s, &p, &r->str[0].len);
		r->str[0].p = (const uint8 *) p;
	}
	else
		for (int j = 0; j < sp->nk; j++)
		{
			if (!sift_par_group_is_str(sp, j))
				r->key[j] = j == sp->nk - 1 ? s[j] & c->last_mask : s[j];
			else if ((uint32) s[j] == CMP_NO_ID)
				r->str[j].len = SIFT_STR_NULL;
			else
				r->str[j] = (SiftStrRef) {(const uint8 *) c->in.arena + c->in.str[(uint32) s[j]].off, c->in.str[(uint32) s[j]].len};
		}
	r->count = cmp_count(c, s);
	for (int m = 0; m < sp->nsum; m++)
		r->sum[m] = s[c->sum0 + m];
}

static inline uint32
text_h32(const SiftStrRef *t)
{
	return cmp_h32(cmp_str_hash((const char *) t->p, t->len));
}

/* The words of the key of the row, with the number of each text in the strings of the table: false when they have no room */
static bool
key_words(SiftCompact *c, const SiftParGroupSpec *sp, const SiftParGroupRow *r, const uint32 *h32, uint64 *w)
{
	for (int j = 0; j < sp->nk; j++)
	{
		const SiftStrRef *t = &r->str[j];

		if (!sift_par_group_is_str(sp, j))
			w[j] = r->key[j];
		else if (t->len == SIFT_STR_NULL)
			w[j] = CMP_NO_ID;
		else if ((w[j] = cmp_intern_h(c, h32 != NULL ? h32[j] : text_h32(t), (const char *) t->p, t->len)) == CMP_NO_ID)
			return false;
	}
	return true;
}

/* The slot of the key of the row, made when the key is new (the table has room for it); NULL when the arena has no room */
static uint64 *
slot_of(SiftCompact *c, const SiftParGroupSpec *sp, const SiftParGroupRow *r, const uint32 *h32)
{
	const SiftStrRef *t = &r->str[0];
	uint64		w[SIFT_PAR_GROUP_KEY_WORDS];

	if (c->strm && t->len == SIFT_STR_NULL)
		return c->null_group;
	if (!cmp_reserve(c, 1, UINT64_MAX))
		return NULL;
	if (c->strm)
		return sstr_upsert(c, h32 != NULL ? h32[0] : text_h32(t), (const char *) t->p, t->len);
	if (!key_words(c, sp, r, h32, w))
		return NULL;
	return cmp_find(c, cmp_key_hash(c, w), w);
}

bool
pgk_add(SiftCompact *c, const SiftParGroupSpec *sp, const SiftParGroupRow *r, const uint32 *h32)
{
	uint64	   *s = slot_of(c, sp, r, h32);

	if (s == NULL)
		return false;
	if (sp->float_sums == 0 && sp->wide_sums == 0 && sift_par_group_minmax_mask(sp) == 0)
		cmp_fold(c, s, r->count, r->sum);
	else
	{
		s[c->cw] += r->count << c->cshift;
		for (int m = 0; m < sp->nsum;)
			if ((sp->float_sums >> m) & 1)
			{
				AggAcc		dst,
							src;

				memcpy(&dst, s + c->sum0 + m, sizeof(dst));
				memcpy(&src, r->sum + m, sizeof(src));
				fsum_combine(&dst, &src, sift_nan_op((sp->avg_sums >> m) & 1, false));
				memcpy(s + c->sum0 + m, &dst, sizeof(dst));
				m += 4;
			}
			else if ((sp->wide_sums >> m) & 1)
			{
				const uint64 lo = s[c->sum0 + m] + r->sum[m];

				s[c->sum0 + m + 1] += r->sum[m + 1] + (lo < s[c->sum0 + m]);
				s[c->sum0 + m] = lo;
				m += 2;
			}
			else if (((sp->min_i64 | sp->max_i64) >> m) & 1)
			{
				if (r->sum[m] != 0)
				{
					const bool	is_min = ((sp->min_i64 >> m) & 1) != 0;
					const int64 sv = (int64) r->sum[m + 1],
								dv = (int64) s[c->sum0 + m + 1];

					if (s[c->sum0 + m] == 0 || (is_min ? sv < dv : sv > dv))
					{
						s[c->sum0 + m] = 1;
						s[c->sum0 + m + 1] = (uint64) sv;
					}
				}
				m += 2;
			}
			else if (((sp->min_f64 | sp->max_f64) >> m) & 1)
			{
				if (r->sum[m] != 0)
				{
					const bool	is_min = ((sp->min_f64 >> m) & 1) != 0;
					double		sv,
								dv;

					memcpy(&sv, &r->sum[m + 1], sizeof(sv));
					memcpy(&dv, &s[c->sum0 + m + 1], sizeof(dv));
					if (s[c->sum0 + m] == 0 || sift_f8_takes(sv, dv, is_min))
					{
						s[c->sum0 + m] = 1;
						s[c->sum0 + m + 1] = r->sum[m + 1];
					}
				}
				m += 2;
			}
			else
			{
				s[c->sum0 + m] += r->sum[m];
				m++;
			}
	}
	return true;
}

uint32
pgk_word_rec_size(const SiftParGroupSpec *sp, bool partial)
{
	const uint32 n = sp->nk + sp->nsum;

	return 8 * (partial ? n + 1 : n <= 1 ? 1 : cmp_slot_words(n));
}

static uint64
mixed_rec_size(const SiftParGroupSpec *sp, bool partial, const SiftParGroupRow *r)
{
	uint64		size = 8 * (sp->nk + sp->nsum + partial);

	for (int j = 0; j < sp->nk; j++)
		size += sift_par_group_is_str(sp, j) ? pad8(r->str[j].len) : 0;
	return size;
}

uint64
pgk_batch_bytes(const SiftParGroupSpec *sp, const SiftParGroupBatch *b, Size *strbytes)
{
	uint64		bytes = (uint64) b->n * (sp->strs ? 8 * (sp->nk + sp->nsum) : pgk_word_rec_size(sp, false));

	*strbytes = 0;
	for (int j = 0; j < sp->nk; j++)
		for (uint32 i = 0; sift_par_group_is_str(sp, j) && i < b->n; i++)
		{
			bytes += pad8(b->str[j][i].len);
			*strbytes += b->str[j][i].len == SIFT_STR_NULL ? 0 : b->str[j][i].len;
		}
	return bytes;
}

/* The hash of the key of the row, which is its partition, and in h32 that of each of its texts */
static uint64
row_hash(const SiftCompact *c, const SiftParGroupSpec *sp, const SiftParGroupRow *r, uint32 *h32)
{
	uint64		h = 0;

	if (!sp->strs)
		return cmp_key_hash(c, r->key);
	for (int j = 0; j < sp->nk; j++)
	{
		const bool	text = sift_par_group_is_str(sp, j);
		const uint64 x = !text ? r->key[j] : r->str[j].len == SIFT_STR_NULL ? 0 : cmp_str_hash((const char *) r->str[j].p, r->str[j].len);

		if (text)
			h32[j] = cmp_h32(x);
		h = sp->nk == 1 ? x : sift_aggk_hash1(x ^ h);
	}
	return h;
}

static bool
put_words(SiftRadixOut *o, uint32 part, const SiftParGroupSpec *sp, bool partial, const SiftParGroupRow *r)
{
	const uint32 words = pgk_word_rec_size(sp, partial) / 8;
	uint64	   *w = sift_radix_reserve(o, part, 8 * words);
	uint32		i = sp->nk;

	if (w == NULL)
		return false;
	memcpy(w, r->key, sp->nk * sizeof(uint64));
	if (partial)
		w[i++] = r->count;
	for (uint32 m = 0; m < sp->nsum; m++)
		w[i++] = r->sum[m];
	for (; i < words; i++)
		w[i] = 0;
	return true;
}

static bool
put_mixed(SiftRadixOut *o, uint32 part, const SiftParGroupSpec *sp, bool partial, const SiftParGroupRow *r, const uint32 *h32)
{
	const uint64 bytes = mixed_rec_size(sp, partial, r);
	uint8	   *q;

	if (bytes > UINT32_MAX || (q = sift_radix_reserve(o, part, (uint32) bytes)) == NULL)
		return false;
	for (int j = 0; j < sp->nk; j++)
	{
		const SiftStrRef *t = &r->str[j];
		const bool	text = sift_par_group_is_str(sp, j);
		const uint32 body = text ? pad8(t->len) : 0;
		const uint64 hdr = text ? ((uint64) t->len << 32) | h32[j] : r->key[j];
		memcpy(q, &hdr, 8);
		q += 8;
		if (body > 0)
		{
			memcpy(q, t->p, t->len);
			memset(q + t->len, 0, body - t->len);
			q += body;
		}
	}
	if (partial)
	{
		memcpy(q, &r->count, 8);
		q += 8;
	}
	memcpy(q, r->sum, sp->nsum * sizeof(uint64));
	return true;
}

bool
pgk_put(const SiftCompact *c, const SiftParGroupSpec *sp, SiftRadixOut *o, bool partial, const SiftParGroupRow *r)
{
	uint32		h32[SIFT_PAR_GROUP_MAX_KEYS];
	const uint32 part = sift_radix_part(row_hash(c, sp, r, h32));

	return sp->strs ? put_mixed(o, part, sp, partial, r, h32) : put_words(o, part, sp, partial, r);
}

bool
pgk_put_to(const SiftParGroupSpec *sp, SiftRadixOut *o, uint32 part, bool partial, const SiftParGroupRow *r)
{
	const uint32 h32[SIFT_PAR_GROUP_MAX_KEYS] = {0};

	return sp->strs ? put_mixed(o, part, sp, partial, r, h32) : put_words(o, part, sp, partial, r);
}

uint32
pgk_parse(const SiftParGroupSpec *sp, bool partial, const uint8 *b, SiftParGroupRow *r, uint32 *h32)
{
	const uint8 *q = b;

	for (int j = 0; j < sp->nk; j++)
	{
		uint64		x;

		memcpy(&x, q, 8);
		q += 8;
		if (!sift_par_group_is_str(sp, j))
			r->key[j] = x;
		else
		{
			r->str[j] = (SiftStrRef) {q, (uint32) (x >> 32)};
			h32[j] = (uint32) x;
			q += pad8(r->str[j].len);
		}
	}
	r->count = 1;
	if (partial)
		memcpy(&r->count, q, 8);
	memcpy(r->sum, q + 8 * partial, sp->nsum * sizeof(uint64));
	return sp->strs ? (uint32) (q - b) + 8 * (partial + sp->nsum) : pgk_word_rec_size(sp, partial);
}

int
pgk_cmp(const SiftParGroupSpec *sp, SiftParGroupKey a, SiftParGroupKey b)
{
	const int	nkeys = sp->nk - sp->has_knulls;
	const uint64 anulls = sp->has_knulls ? a.word[nkeys] : 0;
	const uint64 bnulls = sp->has_knulls ? b.word[nkeys] : 0;

	for (int j = 0; j < nkeys; j++)
	{
		int			c;

		if (!sift_par_group_is_str(sp, j))
		{
			const bool	na = (anulls >> j) & 1;
			const bool	nb = (bnulls >> j) & 1;

			if (na || nb)
				c = na == nb ? 0 : (na == sp->str_nulls_last ? 1 : -1);
			else
				c = a.word[j] == b.word[j] ? 0 : a.word[j] < b.word[j] ? -1 : 1;
		}
		else
		{
			const SiftStrRef *x = &a.str[j],
					   *y = &b.str[j];

			if (x->len == SIFT_STR_NULL || y->len == SIFT_STR_NULL)
				c = x->len == y->len ? 0 : (x->len == SIFT_STR_NULL) == sp->str_nulls_last ? 1 : -1;
			else if ((c = memcmp(x->p, y->p, Min(x->len, y->len))) == 0)
				c = x->len == y->len ? 0 : x->len < y->len ? -1 : 1;
		}
		if (c != 0)
			return c;
	}
	return 0;
}
