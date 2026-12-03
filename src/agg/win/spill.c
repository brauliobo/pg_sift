/*
 * agg/win/spill.c - the sorted spill of a partition of agg/win/spill.h, backed by SiftBlockSort.
 *
 * Each row is encoded directly into a compact binary record:
 *   [uint32 payload_off][int64 seq][order key 0..n_ord-1][payload: tag + column states/cells]
 * avoiding TupleDesc/MinimalTuple boxing and allowing parallel pure-C sorting of in-memory runs.
 */
#include "postgres.h"

#include <math.h>

#include "miscadmin.h"
#include "utils/memutils.h"

#include "agg/batch.h"
#include "agg/order/bsort.h"
#include "agg/win/spill.h"
#include "core/memtrack.h"

#define INLINE_STR		12
#define CODE_NULL_FIRST	(-2)
#define CODE_NULL_LAST	2

typedef enum KeyKind
{
	KEY_INT8,
	KEY_FLOAT8,
	KEY_BYTEA
} KeyKind;

struct SiftWinSpill
{
	MemoryContext cx;
	SiftWinPsSpec spec;
	SiftBlockSort *bs;
	int64		seq;
	size_t		esz[SIFT_AGG_MAX_COLS];
	uint8	   *row_buf;
	size_t		row_cap;
	bool		have_prev;
	int16		prev_code[SIFT_WIN_SORT_KEYS];
	int64		prev_i64[SIFT_WIN_SORT_KEYS];
	double		prev_f64[SIFT_WIN_SORT_KEYS];
	uint8	   *prev_bytes[SIFT_WIN_SORT_KEYS];
	uint32		prev_blen[SIFT_WIN_SORT_KEYS];
	uint32		prev_bcap[SIFT_WIN_SORT_KEYS];
	int64		changes[SIFT_WIN_SORT_KEYS];
};

static KeyKind
key_kind(SiftVecType t)
{
	switch (t)
	{
		case SVEC_I32:
		case SVEC_I64:
		case SVEC_NUM64:
			return KEY_INT8;
		case SVEC_F64:
			return KEY_FLOAT8;
		default:
			return KEY_BYTEA;
	}
}

static inline KeyKind
ord_kind(const SiftWinSpill *sp, int k)
{
	return key_kind(sp->spec.type[sp->spec.ord[k].slot]);
}

static inline int16
value_code(const SiftWinPsKey *key)
{
	return key->desc ? 1 : 0;
}

static inline int16
state_code(const SiftWinPsKey *key, uint8 state)
{
	if (state == SIFT_CELL_STATE_NULL)
		return key->nulls_first ? CODE_NULL_FIRST : CODE_NULL_LAST;
	return (state == SIFT_CELL_STATE_NAN) != key->desc ? 1 : 0;
}

static inline const char *
str_bytes(const SiftStrView *sv)
{
	return sv->len > INLINE_STR ? sv->u.ptr : (const char *) sv->prefix;
}

static inline size_t
long_len(SiftVecType t, const char *cell)
{
	SiftStrView sv;

	if (t != SVEC_STRVIEW)
		return 0;
	memcpy(&sv, cell, sizeof(sv));
	return sv.len > INLINE_STR ? sv.len : 0;
}

static inline void
encode_i128_be(const char *cell, uint8 be[16])
{
	SiftI128	v;

	memcpy(&v, cell, sizeof(v));
	for (int i = 0; i < 8; i++)
	{
		be[i] = (uint8) (((uint64) v.hi ^ (UINT64CONST(1) << 63)) >> (56 - 8 * i));
		be[8 + i] = (uint8) (((uint64) v.lo) >> (56 - 8 * i));
	}
}

static int
win_spill_cmp(const uint8 *a, uint32 alen, uint64 ak0,
			  const uint8 *b, uint32 blen, uint64 bk0, void *arg)
{
	const SiftWinSpill *sp = arg;
	const uint8 *pa = a + sizeof(uint32) + sizeof(int64);
	const uint8 *pb = b + sizeof(uint32) + sizeof(int64);
	int64		sa,
				sb;

	(void) alen;
	(void) blen;
	(void) ak0;
	(void) bk0;
	for (int k = 0; k < sp->spec.n_ord; k++)
	{
		const SiftWinPsKey *key = &sp->spec.ord[k];
		const KeyKind kind = ord_kind(sp, k);
		int16		ca,
					cb;

		memcpy(&ca, pa, sizeof(ca));
		pa += sizeof(ca);
		memcpy(&cb, pb, sizeof(cb));
		pb += sizeof(cb);
		if (ca != cb)
			return ca < cb ? -1 : 1;
		if (kind == KEY_INT8)
		{
			int64		va,
						vb;

			memcpy(&va, pa, sizeof(va));
			pa += sizeof(va);
			memcpy(&vb, pb, sizeof(vb));
			pb += sizeof(vb);
			if (ca == value_code(key) && va != vb)
				return (va < vb) != key->desc ? -1 : 1;
		}
		else if (kind == KEY_FLOAT8)
		{
			double		va,
						vb;

			memcpy(&va, pa, sizeof(va));
			pa += sizeof(va);
			memcpy(&vb, pb, sizeof(vb));
			pb += sizeof(vb);
			if (ca == value_code(key))
			{
				const bool	an = isnan(va),
							bn = isnan(vb);
				int			c = 0;

				if (an || bn)
					c = an == bn ? 0 : (an ? 1 : -1);
				else if (va < vb)
					c = -1;
				else if (va > vb)
					c = 1;
				if (c != 0)
					return key->desc ? -c : c;
			}
		}
		else
		{
			uint32		la,
						lb;
			int			c;

			memcpy(&la, pa, sizeof(la));
			pa += sizeof(la);
			memcpy(&lb, pb, sizeof(lb));
			pb += sizeof(lb);
			if (ca == value_code(key))
			{
				uint32		m = Min(la, lb);

				c = m > 0 ? memcmp(pa, pb, m) : 0;
				if (c == 0 && la != lb)
					c = la < lb ? -1 : 1;
				if (c != 0)
					return (c < 0) != key->desc ? -1 : 1;
			}
			pa += la;
			pb += lb;
		}
	}
	memcpy(&sa, a + sizeof(uint32), sizeof(sa));
	memcpy(&sb, b + sizeof(uint32), sizeof(sb));
	return sa < sb ? -1 : (sa > sb ? 1 : 0);
}

SiftWinSpill *
sift_win_spill_begin(MemoryContext parent, const SiftWinPsSpec *spec, uint64 bytes)
{
	MemoryContext cx = sift_mem_allocset_create(parent, "sift window spill");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftWinSpill *sp = palloc0(sizeof(SiftWinSpill));

	sp->cx = cx;
	sp->spec = *spec;
	for (int c = 0; c < spec->ncols; c++)
		sp->esz[c] = sift_win_ps_elem_size(spec->type[c]);
	sp->bs = sift_bsort_begin_raw(cx, bytes, spec->keep > 0 ? (int64) spec->keep : -1,
								  false, true, win_spill_cmp, sp);
	MemoryContextSwitchTo(old);
	return sp;
}

static void
ensure_row_buf(SiftWinSpill *sp, size_t need)
{
	if (need <= sp->row_cap)
		return;
	sp->row_cap = Max(need, 1024);
	/* check-memory: allow single window spill encode buffer bounded by row width */
	sp->row_buf = sp->row_buf ? repalloc_huge(sp->row_buf, sp->row_cap)
		: MemoryContextAllocHuge(sp->cx, sp->row_cap);
}

void
sift_win_spill_put(SiftWinSpill *sp, uint64 tag, const uint8 *state, const char *const *cell)
{
	const int	n = sp->spec.n_ord;
	size_t		key_bytes = sizeof(uint32) + sizeof(int64);
	size_t		pay_bytes = sizeof(tag);
	uint8	   *p;
	uint32		payload_off;
	int64		seq = sp->seq++;

	CHECK_FOR_INTERRUPTS();
	for (int k = 0; k < n; k++)
	{
		const SiftWinPsKey *key = &sp->spec.ord[k];
		const KeyKind kind = ord_kind(sp, k);
		const uint8 st = state[key->slot];

		key_bytes += sizeof(int16);
		if (kind == KEY_INT8)
			key_bytes += sizeof(int64);
		else if (kind == KEY_FLOAT8)
			key_bytes += sizeof(double);
		else
		{
			uint32		blen = 0;

			if (st == SIFT_CELL_STATE_VALUE)
			{
				if (sp->spec.type[key->slot] == SVEC_NUM128)
					blen = 16;
				else if (sp->spec.type[key->slot] == SVEC_STRVIEW)
				{
					SiftStrView sv;

					memcpy(&sv, cell[key->slot], sizeof(sv));
					blen = sv.len;
				}
			}
			key_bytes += sizeof(uint32) + blen;
		}
	}
	for (int c = 0; c < sp->spec.ncols; c++)
		pay_bytes += 1 + (state[c] == SIFT_CELL_STATE_VALUE ? sp->esz[c] + long_len(sp->spec.type[c], cell[c]) : 0);

	ensure_row_buf(sp, sift_alloc_grow(0, key_bytes + pay_bytes, "a row of a window that spills"));
	payload_off = (uint32) key_bytes;
	p = sp->row_buf;
	memcpy(p, &payload_off, sizeof(payload_off));
	p += sizeof(payload_off);
	memcpy(p, &seq, sizeof(seq));
	p += sizeof(seq);

	for (int k = 0; k < n; k++)
	{
		const SiftWinPsKey *key = &sp->spec.ord[k];
		const KeyKind kind = ord_kind(sp, k);
		const uint8 st = state[key->slot];
		int16		sc = state_code(key, st);

		memcpy(p, &sc, sizeof(sc));
		p += sizeof(sc);
		if (kind == KEY_INT8)
		{
			int64		v = 0;

			if (st == SIFT_CELL_STATE_VALUE)
			{
				if (sp->spec.type[key->slot] == SVEC_I32)
				{
					int32		v32;

					memcpy(&v32, cell[key->slot], sizeof(v32));
					v = v32;
				}
				else
					memcpy(&v, cell[key->slot], sizeof(v));
			}
			memcpy(p, &v, sizeof(v));
			p += sizeof(v);
		}
		else if (kind == KEY_FLOAT8)
		{
			double		v = 0.0;

			if (st == SIFT_CELL_STATE_VALUE)
				memcpy(&v, cell[key->slot], sizeof(v));
			memcpy(p, &v, sizeof(v));
			p += sizeof(v);
		}
		else
		{
			uint32		blen = 0;

			if (st == SIFT_CELL_STATE_VALUE)
			{
				if (sp->spec.type[key->slot] == SVEC_NUM128)
				{
					uint8		be[16];

					blen = 16;
					encode_i128_be(cell[key->slot], be);
					memcpy(p, &blen, sizeof(blen));
					p += sizeof(blen);
					memcpy(p, be, 16);
					p += 16;
					continue;
				}
				if (sp->spec.type[key->slot] == SVEC_STRVIEW)
				{
					SiftStrView sv;

					memcpy(&sv, cell[key->slot], sizeof(sv));
					blen = sv.len;
					memcpy(p, &blen, sizeof(blen));
					p += sizeof(blen);
					if (blen > 0)
						memcpy(p, str_bytes(&sv), blen);
					p += blen;
					continue;
				}
			}
			memcpy(p, &blen, sizeof(blen));
			p += sizeof(blen);
		}
	}

	memcpy(p, &tag, sizeof(tag));
	p += sizeof(tag);
	for (int c = 0; c < sp->spec.ncols; c++)
	{
		const size_t extra = state[c] == SIFT_CELL_STATE_VALUE ? long_len(sp->spec.type[c], cell[c]) : 0;

		*p++ = state[c];
		if (state[c] != SIFT_CELL_STATE_VALUE)
			continue;
		memcpy(p, cell[c], sp->esz[c]);
		p += sp->esz[c];
		if (extra > 0)
		{
			SiftStrView sv;

			memcpy(&sv, cell[c], sizeof(sv));
			memcpy(p, sv.u.ptr, extra);
			p += extra;
		}
	}
	sift_bsort_put_raw(sp->bs, 0, sp->row_buf, (uint32) (p - sp->row_buf));
}

void
sift_win_spill_sort(SiftWinSpill *sp)
{
	sift_bsort_finish(sp->bs);
}

static void
decode_row(const SiftWinSpill *sp, const uint8 *payload, uint16 i, SiftWinSpillOut *out)
{
	const uint8 *p = payload;

	memcpy(&out->tag[i], p, sizeof(uint64));
	p += sizeof(uint64);
	for (int c = 0; c < sp->spec.ncols; c++)
	{
		char	   *cell = out->col[c] + (size_t) i * sp->esz[c];
		const uint8 st = *p++;

		out->state[c][i] = st;
		memset(cell, 0, sp->esz[c]);
		if (st != SIFT_CELL_STATE_VALUE)
			continue;
		memcpy(cell, p, sp->esz[c]);
		p += sp->esz[c];
		if (long_len(sp->spec.type[c], cell) > 0)
		{
			SiftStrView *sv = (SiftStrView *) cell;
			char	   *s = MemoryContextAlloc(out->cx, sv->len);

			memcpy(s, p, sv->len);
			sv->u.ptr = s;
			p += sv->len;
		}
	}
}

static void
count_changes(SiftWinSpill *sp, const uint8 *row, uint16 i, SiftWinSpillOut *out)
{
	const int	n = sp->spec.n_ord;
	const uint8 *p = row + sizeof(uint32) + sizeof(int64);

	for (int k = 0; k < n; k++)
	{
		const KeyKind kind = ord_kind(sp, k);
		int16		sc;

		memcpy(&sc, p, sizeof(sc));
		p += sizeof(sc);
		if (kind == KEY_INT8)
		{
			int64		v;

			memcpy(&v, p, sizeof(v));
			p += sizeof(v);
			if (out->peer[k] != NULL)
			{
				if (sp->have_prev && (sc != sp->prev_code[k] ||
									  (sc == value_code(&sp->spec.ord[k]) && v != sp->prev_i64[k])))
					sp->changes[k]++;
				out->peer[k][i] = sp->changes[k];
				sp->prev_code[k] = sc;
				sp->prev_i64[k] = v;
			}
		}
		else if (kind == KEY_FLOAT8)
		{
			double		v;

			memcpy(&v, p, sizeof(v));
			p += sizeof(v);
			if (out->peer[k] != NULL)
			{
				bool		same = (v == sp->prev_f64[k]) || (isnan(v) && isnan(sp->prev_f64[k]));

				if (sp->have_prev && (sc != sp->prev_code[k] ||
									  (sc == value_code(&sp->spec.ord[k]) && !same)))
					sp->changes[k]++;
				out->peer[k][i] = sp->changes[k];
				sp->prev_code[k] = sc;
				sp->prev_f64[k] = v;
			}
		}
		else
		{
			uint32		blen;

			memcpy(&blen, p, sizeof(blen));
			p += sizeof(blen);
			if (out->peer[k] != NULL)
			{
				bool		same = blen == sp->prev_blen[k] && (blen == 0 || memcmp(p, sp->prev_bytes[k], blen) == 0);

				if (sp->have_prev && (sc != sp->prev_code[k] ||
									  (sc == value_code(&sp->spec.ord[k]) && !same)))
					sp->changes[k]++;
				out->peer[k][i] = sp->changes[k];
				sp->prev_code[k] = sc;
				if (blen > sp->prev_bcap[k])
				{
					uint32		ncap = Max(blen, 64);

					/* check-memory: allow single previous-key compare buffer bounded by key length */
					sp->prev_bytes[k] = sp->prev_bytes[k] ? repalloc_huge(sp->prev_bytes[k], ncap)
						: MemoryContextAllocHuge(sp->cx, ncap);
					sp->prev_bcap[k] = ncap;
				}
				if (blen > 0)
					memcpy(sp->prev_bytes[k], p, blen);
				sp->prev_blen[k] = blen;
			}
			p += blen;
		}
	}
	sp->have_prev = true;
}

uint16
sift_win_spill_read(SiftWinSpill *sp, uint16 m, SiftWinSpillOut *out)
{
	uint16		i = 0;
	const uint8 *row;
	uint32		rlen;

	while (i < m && sift_bsort_next_raw(sp->bs, &row, &rlen))
	{
		uint32		payload_off;

		memcpy(&payload_off, row, sizeof(payload_off));
		count_changes(sp, row, i, out);
		decode_row(sp, row + payload_off, i, out);
		i++;
	}
	return i;
}

void
sift_win_spill_end(SiftWinSpill *sp)
{
	sift_bsort_end(sp->bs);
	MemoryContextDelete(sp->cx);
}
