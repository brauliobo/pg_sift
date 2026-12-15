/*
 * col/f2/pred/pred.c - what a predicate says of one stored value, the same for the scan of the rows (f2_scan.c), the filters on the compressed chunks (col/granule_filter.c) and the skipping
 * indexes (col/skip/probe.c): the order of the floats and of the bytes, a comparison operator, a test of a string.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "utils/formatting.h"
#include "utils/lsyscache.h"

#include "col/f2/pred/pred.h"
#include "col/f2/pred/ext.h"
#include "col/like/simd.h"
#include "core/cmp.h"
#include "core/compat.h"
#include "core/hash.h"
#include "port/pg_bitutils.h"

int
sift_f2_f8_cmp(double a, double b)
{
	if (isnan(a))
		return isnan(b) ? 0 : 1;
	return isnan(b) ? -1 : (a < b ? -1 : a > b);
}

int
sift_f2_str_cmp(const char *a, uint32 alen, const char *b, uint32 blen)
{
	int			c = memcmp(a, b, Min(alen, blen));

	return c != 0 ? c : (alen < blen ? -1 : alen > blen);
}

static bool
sift_f2_cmp_op(SiftColOp op, int c)
{
	switch (op)
	{
		case SIFT_COLOP_EQ:
			return c == 0;
		case SIFT_COLOP_NE:
			return c != 0;
		case SIFT_COLOP_LT:
			return c < 0;
		case SIFT_COLOP_LE:
			return c <= 0;
		case SIFT_COLOP_GT:
			return c > 0;
		default:
			return c >= 0;
	}
}

static uint64
str_hash(const char *s, uint32 len)
{
	uint64		h = UINT64CONST(0xcbf29ce484222325);

	for (uint32 i = 0; i < len; i++)
		h = (h ^ (uint8) s[i]) * UINT64CONST(0x100000001b3);
	return sift_fmix64(h);
}

static uint64
f8_hash(double v)
{
	uint64		bits;

	v = v == 0 ? 0.0 : v;
	memcpy(&bits, &v, sizeof(bits));
	return sift_fmix64(bits);
}

SiftPredSet *
sift_f2_pred_sets_new(MemoryContext cx, int n)
{
	return sift_f2_pred_sets_alloc(cx, n, (Size) work_mem * 1024 / 2);
}

SiftPredSet *
sift_f2_pred_sets_alloc(MemoryContext cx, int n, Size budget)
{
	sift_phase_visit(sift_resource_id(col_pred_membership, pred_sets_alloc_visits, count));
	SiftPredSet *ps = MemoryContextAllocZero(cx, Max(n, 1) * sizeof(SiftPredSet));

	Size	   *remaining = MemoryContextAlloc(cx, sizeof(Size));

	*remaining = budget;
	for (int k = 0; k < n; k++)
	{
		ps[k].cx = cx;
		ps[k].remaining = remaining;
	}
	return ps;
}

typedef uint64 (*ValHash) (const SiftColValue *v);

static uint64
val_hash_i64(const SiftColValue *v)
{
	return sift_fmix64((uint64) v->v.i);
}

static uint64
val_hash_f8(const SiftColValue *v)
{
	return f8_hash(v->v.f);
}

static uint64
val_hash_str(const SiftColValue *v)
{
	return str_hash(v->v.s, v->len);
}

static bool
pred_val_eq(const SiftColValue *a, const SiftColValue *b, int kind)
{
	if (kind == 0)
		return a->v.i == b->v.i;
	if (kind == 1)
		return sift_f2_f8_cmp(a->v.f, b->v.f) == 0;
	return sift_f2_str_cmp(a->v.s, a->len, b->v.s, b->len) == 0;
}

static bool
pred_hash_fill(SiftPredSet *ps, const SiftColPred *p, ValHash hash, int kind)
{
	sift_phase_visit(sift_resource_id(col_pred_membership, pred_hash_fill_visits, count));
	uint32		count = 0;

	for (int j = 0; j < p->nvals; j++)
	{
		uint32		h;

		if (p->vals[j].isnull)
			continue;
		if (kind == 1 && isnan(p->vals[j].v.f))
		{
			ps->has_nan = true;
			continue;
		}
		h = (uint32) hash(&p->vals[j]) & ps->mask;
		while (ps->slots[h] && !pred_val_eq(&p->vals[ps->slots[h] - 1], &p->vals[j], kind))
			h = (h + 1) & ps->mask;
		if (ps->slots[h])
			continue;
		if (++count > (ps->mask + 1) / 2)
			return false;
		ps->slots[h] = j + 1;
	}
	return true;
}

static void
pred_set_build(SiftPredSet *ps, const SiftColPred *p, ValHash hash, int kind)
{
	sift_phase_visit(sift_resource_id(col_pred_membership, pred_set_build_visits, count));
	ps->built = true;
	if (!ps->remaining)
		return;
	for (Size cap = 32; cap <= Min(*ps->remaining, MaxAllocSize) / sizeof(uint32); cap *= 2)
	{
		const Size	bytes = cap * sizeof(uint32);

		ps->mask = cap - 1;
		ps->slots = MemoryContextAllocZero(ps->cx, bytes);
		if (pred_hash_fill(ps, p, hash, kind))
		{
			*ps->remaining -= bytes;
			return;
		}
		pfree(ps->slots);
		ps->slots = NULL;
	}
}

static uint32
unique_ints(int64 *vals, uint32 count)
{
	sift_phase_visit(sift_resource_id(col_pred_membership, unique_ints_visits, count));
	uint32		n = 0;

	qsort(vals, count, sizeof(int64), sift_cmp_i64);
	for (uint32 j = 0; j < count; j++)
		if (n == 0 || vals[j] != vals[n - 1])
			vals[n++] = vals[j];
	return n;
}

const int64 *
sift_f2_pred_i64_set(SiftPredSet *ps, const SiftColPred *p, uint32 *n)
{
	sift_phase_visit(sift_resource_id(col_pred_membership, pred_i64_set_visits, count));
	if (!ps->sorted)
	{
		const Size	cap = ps->remaining ? Min((Size) Max(1, p->nvals), Min(*ps->remaining, MaxAllocSize) / sizeof(int64)) : 0;
		uint32		count = 0, sorted = 0;

		ps->sorted = true;
		if (cap)
		{
			ps->ivals = MemoryContextAlloc(ps->cx, cap * sizeof(int64));
			for (int j = 0; j < p->nvals; j++)
			{
				if (p->vals[j].isnull)
					continue;
				const int64	v = p->vals[j].v.i;

				if (count == cap && count != sorted)
					sorted = count = unique_ints(ps->ivals, count);
				if (sorted && sift_set_meets_i64(ps->ivals, sorted, v, v))
					continue;
				if (count == cap)
				{
					pfree(ps->ivals);
					ps->ivals = NULL;
					break;
				}
				ps->ivals[count++] = v;
			}
			if (ps->ivals)
			{
				ps->nivals = unique_ints(ps->ivals, count);
				const Size	bytes = Max(1U, ps->nivals) * sizeof(int64);

				ps->ivals = repalloc(ps->ivals, bytes);
				*ps->remaining -= bytes;
			}
		}
	}
	*n = ps->nivals;
	return ps->ivals;
}

bool
sift_f2_in_i64(SiftPredSet *ps, const SiftColPred *p, int64 v)
{
	if (ps && p->nvals >= SIFT_PRED_SET_MIN_VALS && !ps->built)
		pred_set_build(ps, p, val_hash_i64, 0);
	if (ps && !ps->slots && ps->ivals)
		return sift_set_meets_i64(ps->ivals, ps->nivals, v, v);
	if (ps == NULL || !ps->slots)
	{
		for (int j = 0; j < p->nvals; j++)
			if (!p->vals[j].isnull && v == p->vals[j].v.i)
				return true;
		return false;
	}
	for (uint32 h = (uint32) (sift_fmix64((uint64) v) & ps->mask); ps->slots[h] != 0; h = (h + 1) & ps->mask)
		if (p->vals[ps->slots[h] - 1].v.i == v)
			return true;
	return false;
}

bool
sift_f2_in_f8(SiftPredSet *ps, const SiftColPred *p, double v)
{
	if (ps && p->nvals >= SIFT_PRED_SET_MIN_VALS && !ps->built)
		pred_set_build(ps, p, val_hash_f8, 1);
	if (ps == NULL || !ps->slots)
	{
		for (int j = 0; j < p->nvals; j++)
			if (!p->vals[j].isnull && sift_f2_f8_cmp(v, p->vals[j].v.f) == 0)
				return true;
		return false;
	}
	if (isnan(v))
		return ps->has_nan;
	for (uint32 h = (uint32) (f8_hash(v) & ps->mask); ps->slots[h] != 0; h = (h + 1) & ps->mask)
		if (sift_f2_f8_cmp(v, p->vals[ps->slots[h] - 1].v.f) == 0)
			return true;
	return false;
}

bool
sift_f2_in_str(SiftPredSet *ps, const SiftColPred *p, const char *s, uint32 len)
{
	if (ps && p->nvals >= SIFT_PRED_SET_MIN_VALS && !ps->built)
		pred_set_build(ps, p, val_hash_str, 2);
	if (ps == NULL || !ps->slots)
	{
		for (int j = 0; j < p->nvals; j++)
			if (!p->vals[j].isnull && sift_f2_str_cmp(s, len, p->vals[j].v.s, p->vals[j].len) == 0)
				return true;
		return false;
	}
	for (uint32 h = (uint32) (str_hash(s, len) & ps->mask); ps->slots[h] != 0; h = (h + 1) & ps->mask)
		if (sift_f2_str_cmp(s, len, p->vals[ps->slots[h] - 1].v.s, p->vals[ps->slots[h] - 1].len) == 0)
			return true;
	return false;
}

static const SiftLikeNeedle *
pred_needle(SiftPredSet *ps, const SiftColPred *p, bool fold, SiftLikeNeedle *tmp)
{
	if (ps != NULL)
	{
		if (!ps->needle_built)
		{
			sift_like_needle_borrow(&ps->needle, (const uint8 *) p->vals[0].v.s, p->vals[0].len, fold);
			ps->needle_built = true;
		}
		return &ps->needle;
	}
	sift_like_needle_borrow(tmp, (const uint8 *) p->vals[0].v.s, p->vals[0].len, fold);
	return tmp;
}

bool
sift_f2_icontains_utf8(Oid collid, const SiftLikeNeedle *nd, const char *s, uint32 len)
{
	char	   *low;
	size_t		llen;
	bool		hit;

	if (nd->len == 0)
		return true;
	low = str_tolower(s, len, collid);
	llen = strlen(low);
	hit = llen >= nd->len && memmem(low, llen, nd->bytes, nd->len) != NULL;
	pfree(low);
	return hit;
}

static bool
str_contains(SiftPredSet *ps, const SiftColPred *p, const char *s, uint32 len)
{
	SiftLikeNeedle tmp;
	const SiftLikeNeedle *nd = pred_needle(ps, p, false, &tmp);

	return nd->len == 0 || sift_like_find(nd, (const uint8 *) s, len) >= 0;
}

/* ILIKE '%abc%' under C or UTF-8 ASCII-lowering collations: needle is cached once in ps and folded ASCII is searched with exact str_tolower fallback on MAYBE rows */
static bool
str_icontains(SiftPredSet *ps, const SiftColPred *p, const char *s, uint32 len)
{
	SiftLikeNeedle tmp;
	const SiftLikeNeedle *nd = pred_needle(ps, p, true, &tmp);

	if (p->collid == InvalidOid || sift_ctype_is_c(p->collid))
		return sift_like_find(nd, (const uint8 *) s, len) >= 0;
	{
		SiftLikeVerdict lv = sift_like_test(nd, (const uint8 *) s, len);

		if (lv != SIFT_LIKE_MAYBE)
			return lv == SIFT_LIKE_YES;
		return sift_f2_icontains_utf8(p->collid, nd, s, len);
	}
}

bool
sift_f2_str_pred(const SiftColPred *p, const char *s, uint32 len)
{
	return sift_f2_str_pred_in(NULL, p, s, len);
}

bool
sift_f2_str_pred_in(SiftPredSet *ps, const SiftColPred *p, const char *s, uint32 len)
{
	const SiftColValue *v = &p->vals[0];

	switch (p->op)
	{
		case SIFT_COLOP_PREFIX:
			return len >= v->len && memcmp(s, v->v.s, v->len) == 0;
		case SIFT_COLOP_SUFFIX:
			return len >= v->len && memcmp(s + len - v->len, v->v.s, v->len) == 0;
		case SIFT_COLOP_CONTAINS:
			return str_contains(ps, p, s, len);
		case SIFT_COLOP_ICONTAINS:
			return str_icontains(ps, p, s, len);
		case SIFT_COLOP_NOTCONTAINS:
			return !str_contains(ps, p, s, len);
		case SIFT_COLOP_IN:
		case SIFT_COLOP_NOTIN:
			return sift_f2_in_str(ps, p, s, len) == (p->op == SIFT_COLOP_IN);
		default:
			return sift_f2_cmp_op(p->op, sift_f2_str_cmp(s, len, v->v.s, v->len));
	}
}

/* The bytes of a string decide a test of the collation only where equal strings are equal bytes (a deterministic collation) and, for a range, where the bytes are the order (the C collation) */
bool
sift_f2_collation_undecided(const SiftColPred *p)
{
	if (p->collid == InvalidOid)
		return false;
	return !sift_collation_deterministic(p->collid) || (sift_col_pred_is_bound(p) && !sift_collate_is_c(p->collid));
}

uint8
sift_f2_leaf_type(const SiftColDef *d)
{
	if (d->store == SIFT_COLS_STR)
		return SIFT_COLTAG_STRING;
	return d->type == SIFT_COLT_BOOL ? SIFT_COLTAG_BOOLEAN : SIFT_COLTAG_NUMBER;
}

static uint8
sift_f2_json_type(const SiftColDef *d, bool isnull, uint8 tag)
{
	if (!isnull)
		return tag != 0 ? tag : sift_f2_leaf_type(d);
	return (tag >= SIFT_COLTAG_STRING && tag <= SIFT_COLTAG_ARRAY) || tag == SIFT_COLTAG_JNULL || tag == SIFT_COLTAG_UNSURE ? tag : 0;
}

static SiftLikeVerdict
sift_f2_str_verdict_in(SiftPredSet *ps, const SiftColPred *p, const char *s, uint32 len)
{
	switch (p->op)
	{
		case SIFT_COLOP_IPREFIX:
		case SIFT_COLOP_IEQ:
			return sift_f2_iprefix_test(s, len, (const uint8 *) p->vals[0].v.s, p->vals[0].len, p->op == SIFT_COLOP_IEQ, p->vals[1].v.i != 0);
		case SIFT_COLOP_IIN:
			if (ps != NULL)
			{
				if (ps->iin == NULL)
				{
					MemoryContext old = MemoryContextSwitchTo(ps->cx);

					ps->iin = sift_f2_iin_set_new(p);
					MemoryContextSwitchTo(old);
				}
				return sift_f2_iin_test(ps->iin, s, len);
			}
			else
			{
				SiftIinSet *set = sift_f2_iin_set_new(p);
				SiftLikeVerdict v = sift_f2_iin_test(set, s, len);

				sift_f2_iin_set_free(set);
				return v;
			}
		case SIFT_COLOP_ARR_OVERLAP:
		case SIFT_COLOP_ARR_CONTAINS:
			return sift_f2_arr_match((SiftArrQuery *) p->vals[0].v.s, (const uint8 *) s, len, p->op == SIFT_COLOP_ARR_CONTAINS);
		default:
			return sift_f2_str_pred_in(ps, p, s, len) ? SIFT_LIKE_YES : SIFT_LIKE_NO;
	}
}

SiftLikeVerdict
sift_f2_str_verdict(const SiftColPred *p, const char *s, uint32 len)
{
	return sift_f2_str_verdict_in(NULL, p, s, len);
}

/* The operators of the hybrid scan the stored bytes decide: an array operator on the head of an array that keeps its image, compared by its bytes or a deterministic collation, a case folded prefix or equality under a collation whose lower() maps ASCII capitals to ASCII lower case */
static bool
ext_decided(const SiftColDef *d, const SiftColPred *p)
{
	if (p->op == SIFT_COLOP_ARR_OVERLAP || p->op == SIFT_COLOP_ARR_CONTAINS)
		return sift_col_def_arrlen_head(d) && !(d->flags & SIFT_COLD_NOIMAGE) && (p->collid == InvalidOid || sift_collation_deterministic(p->collid));
	if (p->op == SIFT_COLOP_IIN)
	{
		if (d->store != SIFT_COLS_STR || sift_col_def_is_wide(d) || d->lane != 0 ||
			(p->collid != InvalidOid && (!sift_collation_deterministic(p->collid) || !sift_collation_ascii_lower(p->collid))))
			return false;
		for (int j = 0; j < p->nvals; j++)
			if (!p->vals[j].isnull && sift_like_has_high((const uint8 *) p->vals[j].v.s, p->vals[j].len))
				return false;
		return true;
	}
	return d->store == SIFT_COLS_STR && !sift_col_def_is_wide(d) && d->lane == 0 && p->collid != InvalidOid &&
		sift_collation_deterministic(p->collid) && sift_collation_ascii_lower(p->collid) &&
		!sift_like_has_high((const uint8 *) p->vals[0].v.s, p->vals[0].len);
}

static bool
icontains_undecided(const SiftColPred *p)
{
	if (p->collid == InvalidOid || !sift_collation_deterministic(p->collid))
		return true;
	if (sift_ctype_is_c(p->collid))
		return false;
	return !sift_collation_ascii_lower(p->collid) || sift_like_has_high((const uint8 *) p->vals[0].v.s, p->vals[0].len);
}

/* A value the leaf holds in a form the test cannot judge (a wide number, the image of an array or a range, a pattern that folds case under a non-ASCII-lowering collation, a string the bytes of a collation do not order): the heap decides */
bool
sift_f2_undecided(const SiftColDef *d, const SiftColPred *p)
{
	if (sift_col_def_net_lane(d))
		return false;
	if (SIFT_COLOP_IS_EXT(p->op))
		return !ext_decided(d, p);
	if (d->type == SIFT_COLT_OTHER)
		return p->op != SIFT_COLOP_ISNULL && p->op != SIFT_COLOP_NOTNULL;	/* the image of a datum says whether it is NULL and nothing else */
	return sift_col_def_is_wide(d) || (d->lane > 0 && !sift_f2_card_lane(d)) || (d->flags & SIFT_COLD_LOSSY) || d->type == SIFT_COLT_VARLENA || d->type == SIFT_COLT_TIMETZ || p->op == SIFT_COLOP_SHAPE ||
		(p->op == SIFT_COLOP_ICONTAINS && icontains_undecided(p)) || (d->store == SIFT_COLS_STR && sift_f2_collation_undecided(p));
}

/* a numeric NaN is above every number and equals itself, whatever constant (a number) a comparison holds */
static Verdict
numeric_nan_verdict(SiftColOp op)
{
	switch (op)
	{
		case SIFT_COLOP_GT:
		case SIFT_COLOP_GE:
		case SIFT_COLOP_NOTNULL:
			return V_YES;
		case SIFT_COLOP_EQ:
		case SIFT_COLOP_LT:
		case SIFT_COLOP_LE:
		case SIFT_COLOP_IN:
		case SIFT_COLOP_ISNULL:
			return V_NO;
		default:
			return V_MAYBE;
	}
}

/* A test of the integers of a lane: NULL with a tag is a bound the lane does not hold (col/shape.c), which the heap decides */
static Verdict
lane_row(const SiftColPred *p, const ColView *cv, int r)
{
	if (cv->isnull[r])
		return cv->tag != NULL && cv->tag[r] != 0 ? V_MAYBE : V_NO;
	if (p->op == SIFT_COLOP_NOTNULL)
		return V_YES;
	if (p->op == SIFT_COLOP_IN)
		return sift_f2_in_i64(NULL, p, cv->i[r]) ? V_YES : V_NO;
	return sift_f2_cmp_op(p->op, cv->i[r] < p->vals[0].v.i ? -1 : cv->i[r] > p->vals[0].v.i) ? V_YES : V_NO;
}

/* A containment or equality test of a range or a network (cv[1 ..]: the views of its lanes): a row that no alternative of its lanes passes fails it, the heap decides the others */
static Verdict
shape_row(const SiftColPred *p, const ColView *cv, int r)
{
	const SiftColWTest *t = (const SiftColWTest *) p->vals[0].v.s;
	const SiftColPred *alt[2];
	int			npred[2];
	int			nalt = sift_colw_alts(t, alt, npred);

	for (int a = 0; a < nalt; a++)
	{
		int			k = 0;

		while (k < npred[a] && lane_row(&alt[a][k], &cv[alt[a][k].col - p->col], r) != V_NO)
			k++;
		if (k == npred[a])
			return V_MAYBE;
	}
	return nalt > 0 || t->verdict == SIFT_COLW_NONE ? V_NO : V_MAYBE;
}

/* A test of the string of a row: the cell of a wide value of a sift_table (SIFT_COLTAG_WIDE_BLOB) is its datum, whose bytes follow its header */
static Verdict
str_row(const SiftColPred *p, SiftPredSet *ps, const ColView *cv, int r)
{
	const bool	wide = cv->tag != NULL && cv->tag[r] == SIFT_COLTAG_WIDE_BLOB;
	const char *s;
	uint32		len;

	if (cv->dcode != NULL)
	{
		const uint32 code = cv->dcode[r];

		s = cv->dict->bytes + cv->dict->off[code];
		len = cv->dict->off[code + 1] - cv->dict->off[code];
	}
	else
	{
		s = wide ? VARDATA_ANY(cv->s[r]) : cv->s[r];
		len = wide ? VARSIZE_ANY_EXHDR(cv->s[r]) : cv->slen[r];
	}
	if (p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN)
		return sift_f2_str_pred_in(ps, p, s, len) ? V_YES : V_NO;
	return (Verdict) sift_f2_str_verdict_in(ps, p, s, len);
}

Verdict
sift_f2_pred_row(const SiftColDef *d, const SiftColPred *p, SiftPredSet *ps, const ColView *cv, int r)
{
	bool		isnull;

	if (p->op == SIFT_COLOP_KEY_EXISTS)
		return cv->keyp[r] ? V_YES : V_NO;
	isnull = cv->isnull[r];
	if (p->op == SIFT_COLOP_JSON_TYPE)
	{
		uint8		type = sift_f2_json_type(d, isnull, cv->tag != NULL ? cv->tag[r] : 0);

		return type == SIFT_COLTAG_UNSURE ? V_MAYBE : (p->vals[0].v.i >> type) & 1 ? V_YES : V_NO;
	}
	if (isnull && cv->tag != NULL && cv->tag[r] == SIFT_COLTAG_UNSURE && d->type == SIFT_COLT_NUMERIC)
		return numeric_nan_verdict(p->op);
	if (isnull && cv->tag != NULL && cv->tag[r] != 0)
		return p->exc_pass ? V_YES : V_MAYBE;
	if (p->op == SIFT_COLOP_ISNULL)
		return isnull ? V_YES : V_NO;
	if (p->op == SIFT_COLOP_NOTNULL)
		return isnull ? V_NO : V_YES;
	if (isnull)
		return V_NO;
	if (p->op == SIFT_COLOP_SHAPE)
		return shape_row(p, cv, r);
	if (sift_f2_undecided(d, p))
		return V_MAYBE;
	if (cv->kind == SIFT_CELL_STR)
		return str_row(p, ps, cv, r);
	if (p->op == SIFT_COLOP_IN || p->op == SIFT_COLOP_NOTIN)
		return (cv->kind == SIFT_CELL_INT ? sift_f2_in_i64(ps, p, cv->i[r]) : sift_f2_in_f8(ps, p, cv->f[r])) == (p->op == SIFT_COLOP_IN) ? V_YES : V_NO;
	return sift_f2_cmp_op(p->op, cv->kind == SIFT_CELL_INT ? (cv->i[r] < p->vals[0].v.i ? -1 : cv->i[r] > p->vals[0].v.i) : sift_f2_f8_cmp(cv->f[r], p->vals[0].v.f)) ? V_YES : V_NO;
}

bool
sift_f2_pred_int_refuse(const SiftColDef *d, const SiftColPred *p, const ColView *cv, int n, uint64 *sel)
{
	if (cv->kind != SIFT_CELL_INT || cv->tag != NULL || p->op < SIFT_COLOP_EQ || p->op > SIFT_COLOP_GE || sift_f2_undecided(d, p))
		return false;

	const int64 c = p->vals[0].v.i;

	for (int w = 0; w * 64 < n; w++)
		for (uint64 bits = sel[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + pg_rightmost_one_pos64(bits);

			if (cv->isnull[r] || !sift_f2_cmp_op(p->op, SIFT_CMP3(cv->i[r], c)))
				sel[w] &= ~(UINT64CONST(1) << (r & 63));
		}
	return true;
}

void
sift_f2_pred_refuse(const SiftColDef *d, const SiftColPred *p, SiftPredSet *ps, const ColView *cv, int n, uint64 *sel)
{
	if (sift_f2_pred_int_refuse(d, p, cv, n, sel))
		return;
	for (int w = 0; w * 64 < n; w++)
		for (uint64 bits = sel[w]; bits != 0; bits &= bits - 1)
		{
			const int	r = w * 64 + pg_rightmost_one_pos64(bits);

			if (sift_f2_pred_row(d, p, ps, cv, r) == V_NO)
				sel[w] &= ~(UINT64CONST(1) << (r & 63));
		}
}

int
sift_f2_net_lane_preds(const SiftColDef *defs, SiftColPred *preds, int n)
{
	int			out = n;

	for (int i = 0; i < n; i++)
	{
		const SiftColPred *alt[2];
		int			npred[2];

		if (preds[i].op != SIFT_COLOP_SHAPE || sift_col_def_shape(&defs[preds[i].col]) != SIFT_COL_SHAPE_INET ||
			sift_colw_alts((const SiftColWTest *) preds[i].vals[0].v.s, alt, npred) != 1)
			continue;
		memcpy(&preds[out], alt[0], npred[0] * sizeof(SiftColPred));
		out += npred[0];
	}
	return out;
}
