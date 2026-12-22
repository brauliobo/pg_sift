/*
 * agg/filter/eval.c - the clauses of FILTER (WHERE ..) over the vectors of a batch (agg/filter/eval.h).
 */
#include "agg/filter/eval.h"
#include "agg/datum.h"
#include "agg/batch.h"
#include "agg/scalar.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "utils/fmgrprotos.h"
#include "utils/numeric.h"
#include "core/popcount.h"
#include "core/scan_types.h"
#include "core/wide_datum.h"

static inline bool
op_holds(SiftPredOp op, int c)
{
	switch (op)
	{
		case SPO_EQ:
			return c == 0;
		case SPO_NE:
			return c != 0;
		case SPO_LT:
			return c < 0;
		case SPO_LE:
			return c <= 0;
		case SPO_GT:
			return c > 0;
		default:
			return c >= 0;
	}
}

static inline const uint8 *
str_bytes(const SiftStrView *s)
{
	return s->len <= 12 ? s->prefix : (const uint8 *) s->u.ptr;
}

static inline void
str_cell(const SiftVec *v, uint32 r, const uint8 **bytes, uint32 *len)
{
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		*bytes = (const uint8 *) (d->bytes + d->off[code]);
		*len = d->off[code + 1] - d->off[code];
		return;
	}
	{
		const SiftStrView *s = &((const SiftStrView *) v->data)[r];

		*bytes = str_bytes(s);
		*len = s->len;
	}
}

static SiftPredValue
pred_value(const SiftVec *v, uint32 r, SiftPredKind kind)
{
	if (kind == SPK_F64)
		return (SiftPredValue) {.f = ((const double *) v->data)[r]};
	if (kind == SPK_WIDE)
		return (SiftPredValue) {.wide = ((const sift_w128 *) v->data)[r]};
	if (kind == SPK_NUM)
		return (SiftPredValue) {.num = ((const Datum *) v->data)[r]};
	if (kind == SPK_STR)
	{
		const uint8 *bytes;
		uint32		len;

		str_cell(v, r, &bytes, &len);
		return (SiftPredValue) {.s = {bytes, len}};
	}
	return (SiftPredValue) {.i = sift_vec_int(v, r)};
}

static int
value_cmp(const void *a, const void *b, void *arg)
{
	const SiftPredValue *x = a,
			   *y = b;

	switch (*(const SiftPredKind *) arg)
	{
		case SPK_INT:
			return sift_i64_cmp(x->i, y->i);
		case SPK_F64:
			return sift_f8_cmp(x->f, y->f);
		case SPK_WIDE:
			return (x->wide > y->wide) - (x->wide < y->wide);
		case SPK_NUM:
			return DatumGetInt32(DirectFunctionCall2(numeric_cmp, x->num, y->num));
		default:
			return x->s.len != y->s.len ? sift_i64_cmp(x->s.len, y->s.len) : x->s.len == 0 ? 0 : memcmp(x->s.bytes, y->s.bytes, x->s.len);
	}
}

static uint32
value_hash(SiftPredKind kind, SiftPredValue value)
{
	switch (kind)
	{
		case SPK_INT:
			return hash_bytes((const unsigned char *) &value.i, sizeof(value.i));
		case SPK_WIDE:
			return hash_bytes((const unsigned char *) &value.wide, sizeof(value.wide));
		case SPK_NUM:
			return DatumGetUInt32(DirectFunctionCall1(hash_numeric, value.num));
		case SPK_F64:
			if (isnan(value.f))
				return 0;
			if (value.f == 0)
				value.f = 0;
			return hash_bytes((const unsigned char *) &value.f, sizeof(value.f));
		default:
			return hash_bytes(value.s.bytes, value.s.len);
	}
}

void
sift_in_set_add_numeric(SiftInSet *set, Datum num, int scale)
{
	const Numeric n = DatumGetNumeric(num);
	char	   *text;
	sift_w128	value;
	bool		ok;

	if (numeric_is_nan(n))
		set->has_nan = true;
	else if (numeric_is_inf(n))
	{
		const bool	neg = DatumGetBool(DirectFunctionCall2(numeric_lt, num, NumericGetDatum(int64_to_numeric(0))));

		if (set->kind == SPK_INT)
			set->values[set->n++].i = neg ? PG_INT64_MIN : PG_INT64_MAX;
		else
			set->values[set->n++].wide = neg ? SIFT_W128_MIN : SIFT_W128_MAX;
	}
	else
	{
		text = DatumGetCString(DirectFunctionCall1(numeric_out, num));
		ok = sift_col_decimal_to_w128(text, scale, &value) == SIFT_W128_OK && (set->kind == SPK_WIDE ? value > SIFT_W128_MIN && value < SIFT_W128_MAX : value > PG_INT64_MIN && value < PG_INT64_MAX);
		pfree(text);
		if (ok && set->kind == SPK_INT)
			set->values[set->n++].i = (int64) value;
		else if (ok)
			set->values[set->n++].wide = value;
	}
}

void
sift_in_set_build(SiftInSet *set, MemoryContext cx)
{
	if (set->n <= 16)
	{
		if (set->n > 1)
			qsort_arg(set->values, set->n, sizeof(*set->values), value_cmp, &set->kind);
		return;
	}
	uint32 cap = 32;

	while (cap < set->n * 2)
		cap <<= 1;
	set->mask = cap - 1;
	set->lookup = MemoryContextAllocZero(cx, cap * sizeof(*set->lookup));
	for (uint32 i = 0; i < set->n; i++)
	{
		uint32 slot = value_hash(set->kind, set->values[i]) & set->mask;

		while (set->lookup[slot] != 0)
		{
			if (value_cmp(&set->values[i], &set->values[set->lookup[slot] - 1], &set->kind) == 0)
				break;
			slot = (slot + 1) & set->mask;
		}
		set->lookup[slot] = i + 1;
	}
}

static bool
sift_in_set_has(const SiftInSet *set, SiftPredValue value)
{
	uint32		lo = 0,
				hi = set->n;

	if (set->lookup != NULL)
	{
		uint32 slot = value_hash(set->kind, value) & set->mask;

		for (; set->lookup[slot] != 0; slot = (slot + 1) & set->mask)
			if (value_cmp(&value, &set->values[set->lookup[slot] - 1], (void *) &set->kind) == 0)
				return true;
		return false;
	}
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const int	cmp = value_cmp(&value, &set->values[mid], (void *) &set->kind);

		if (cmp == 0)
			return true;
		if (cmp < 0)
			hi = mid;
		else
			lo = mid + 1;
	}
	return false;
}

bool
sift_in_set_has_row(const SiftInSet *set, const SiftVec *v, uint32 r)
{
	return sift_in_set_has(set, pred_value(v, r, set->kind));
}

static bool
pred_holds(const SiftPred *p, const SiftVec *v, uint32 r)
{
	const bool	nan = sift_vec_nan_at(v, r);
	const bool	valid = sift_vec_valid_at(v, r);
	const bool	in = p->op == SPO_IN || p->op == SPO_NOT_IN;

	if (p->op == SPO_IS_NULL || p->op == SPO_NOT_NULL)
		return (valid || nan) == (p->op == SPO_NOT_NULL);
	if (in)
	{
		if (p->empty_array)
			return p->op == SPO_NOT_IN;
		if (!(valid || nan))
			return false;
		return (nan ? p->set.has_nan : sift_in_set_has_row(&p->set, v, r)) != (p->op == SPO_NOT_IN);
	}
	if (nan)
		return p->op == SPO_NE || p->op == SPO_GT || p->op == SPO_GE;
	if (!valid)
		return false;
	if (p->kind == SPK_INT)
		return op_holds(p->op, sift_i64_cmp(sift_vec_int(v, r), p->i));
	if (p->kind == SPK_F64)
		return op_holds(p->op, sift_f8_cmp(((const double *) v->data)[r], p->f));
	{
		const uint8 *bytes;
		uint32		len;

		str_cell(v, r, &bytes, &len);
		if (p->op == SPO_LIKE)
			return sift_like_shape_holds(p->like, &p->needle, bytes, len);
		return (len == p->s.len && (len == 0 || memcmp(bytes, p->s.bytes, len) == 0)) == (p->op == SPO_EQ);
	}
}

bool
sift_clause_reads(const SiftClause *c, int vec)
{
	bool		reads = false;

	for (int i = 0; i < c->npred && !reads; i++)
		reads = c->pred[i].vec == vec;
	return reads;
}

static inline uint64
eval_int_cmp_word(SiftPredOp op, const SiftVec *v, uint32 base, uint32 lim, int64 target)
{
	uint64		m = 0;

	if (v->type == SVEC_I64 || v->type == SVEC_NUM64)
	{
		const int64 *d = (const int64 *) v->data + base;

		for (uint32 b = 0; b < lim; b++)
			m |= (uint64) op_holds(op, sift_i64_cmp(d[b], target)) << b;
		return m;
	}
	if (v->type == SVEC_I32)
	{
		const int32 *d = (const int32 *) v->data + base;

		for (uint32 b = 0; b < lim; b++)
			m |= (uint64) op_holds(op, sift_i64_cmp((int64) d[b], target)) << b;
		return m;
	}
	{
		const uint8 *d = (const uint8 *) v->data + base;

		for (uint32 b = 0; b < lim; b++)
			m |= (uint64) op_holds(op, sift_i64_cmp((int64) d[b], target)) << b;
		return m;
	}
}

void
sift_clause_eval(const SiftClause *c, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out)
{
	const uint32 words = (n_raw + 63) / 64;

	memset(out, 0, sizeof(uint64) * SIFT_VEC_WORDS);
	for (uint32 w = 0; w < words; w++)
		out[w] = active != NULL ? active[w] :
			w + 1 < words || (n_raw & 63) == 0 ? ~UINT64_C(0) : (UINT64_C(1) << (n_raw & 63)) - 1;
	for (int i = 0; i < c->npred;)
	{
		const int	group = c->pred[i].group;
		uint64		any[SIFT_VEC_WORDS] = {0};
		uint64		live = 0;

		do
		{
			const SiftPred *p = &c->pred[i++];
			const SiftVec *v = vecs[p->vec];

			if (p->op == SPO_IS_NULL || p->op == SPO_NOT_NULL)
			{
				const bool	want_nn = p->op == SPO_NOT_NULL;

				for (uint32 w = 0; w < words; w++)
				{
					const uint64 rows = out[w] & ~any[w];

					if (rows == 0)
						continue;
					{
						const uint64 vm = (v->all_valid ? ~UINT64_C(0) : v->valid[w]) | (v->nan != NULL ? v->nan[w] : 0);

						any[w] |= rows & (want_nn ? vm : ~vm);
					}
				}
				continue;
			}
			if (p->kind == SPK_INT && p->op >= SPO_EQ && p->op <= SPO_GE && v->nan == NULL &&
				(v->type == SVEC_I64 || v->type == SVEC_NUM64 || v->type == SVEC_I32 || v->type == SVEC_BOOL))
			{
				for (uint32 w = 0; w < words; w++)
				{
					const uint64 rows = (out[w] & ~any[w]) & (v->all_valid ? ~UINT64_C(0) : v->valid[w]);

					if (rows == 0)
						continue;
					if ((rows & (rows - 1)) != 0 && sift_pc64(rows) >= 12)
					{
						const uint32 base = 64 * w;
						const uint32 lim = Min(64U, n_raw - base);

						any[w] |= rows & eval_int_cmp_word(p->op, v, base, lim, p->i);
					}
					else
					{
						for (uint64 m = rows; m != 0; m &= m - 1)
						{
							const uint32 bit = pg_rightmost_one_pos64(m);

							any[w] |= (uint64) op_holds(p->op, sift_i64_cmp(sift_vec_int(v, 64 * w + bit), p->i)) << bit;
						}
					}
				}
				continue;
			}
			for (uint32 w = 0; w < words; w++)
				for (uint64 rows = out[w] & ~any[w]; rows != 0; rows &= rows - 1)
				{
					const uint32 bit = pg_rightmost_one_pos64(rows);

					any[w] |= (uint64) pred_holds(p, v, 64 * w + bit) << bit;
				}
		} while (group != 0 && i < c->npred && c->pred[i].group == group);
		for (uint32 w = 0; w < words; w++)
		{
			out[w] &= any[w];
			live |= out[w];
		}
		if (live == 0)
			break;
	}
}

void
sift_clause_pred_reach(const SiftClause *c, int idx, SiftVec *const *vecs, uint32 n_raw, const uint64 *active, uint64 *out)
{
	const uint32 words = (n_raw + 63) / 64;
	int			group_start = idx;

	if (c->pred[idx].group != 0)
		while (group_start > 0 && c->pred[group_start - 1].group == c->pred[idx].group)
			group_start--;
	if (group_start == 0)
	{
		memset(out, 0, sizeof(uint64) * SIFT_VEC_WORDS);
		for (uint32 w = 0; w < words; w++)
			out[w] = active != NULL ? active[w] :
				w + 1 < words || (n_raw & 63) == 0 ? ~UINT64_C(0) : (UINT64_C(1) << (n_raw & 63)) - 1;
	}
	else
	{
		SiftClause	prefix = *c;

		prefix.npred = group_start;
		sift_clause_eval(&prefix, vecs, n_raw, active, out);
	}
	if (group_start < idx)
	{
		SiftClause	or_pre = {0};
		uint64		or_true[SIFT_VEC_WORDS];

		or_pre.npred = idx - group_start;
		memcpy(or_pre.pred, c->pred + group_start, sizeof(SiftPred) * or_pre.npred);
		sift_clause_eval(&or_pre, vecs, n_raw, out, or_true);
		for (uint32 w = 0; w < words; w++)
			out[w] &= ~or_true[w];
	}
}

void
sift_clause_union_rows(const SiftClause *clauses, SiftVec *const *vecs, uint32 n_raw,
					   const uint64 *active, uint64 gates, uint64 all_true, uint64 *out)
{
	uint64		bits[SIFT_VEC_WORDS];

	if ((gates & all_true) != 0)
	{
		memcpy(out, active, sizeof(uint64) * SIFT_VEC_WORDS);
		return;
	}
	memset(out, 0, sizeof(uint64) * SIFT_VEC_WORDS);
	for (; gates != 0; gates &= gates - 1)
	{
		memset(bits, 0, sizeof(bits));
		sift_clause_eval(&clauses[pg_rightmost_one_pos64(gates)], vecs, n_raw, NULL, bits);
		for (int w = 0; w < SIFT_VEC_WORDS; w++)
			out[w] |= bits[w] & active[w];
	}
}
