/*
 * agg/group/ext.c - the aggregates of agg/group/ext.h in the groups of Sift Aggregate: the rows folded into a AggAcc, the states merged when a group is resolved from a spill or a worker, and the
 * Datums they leave as. group.c calls these for the kinds group_is_ext names.
 *
 * SAGG_COUNT_ROWS counts the rows of a group by the key of the row (unique in the table), each at its first pair: the pairs of a row come one after another, so n is the rows, v0 the key of the
 * first and v1 of the last. A row whose pairs straddle the spill of its group, or a merge of two states, counts once: the later state starts with the row the earlier one ended with.
 */
#include "postgres.h"

#include "utils/builtins.h"

#include "agg/group/ext.h"
#include "agg/group/int.h"
#include "agg/osa/round.h"
#include "agg/pct.h"

static const struct
{
	const char *name;
	SiftAggKind	kind;
	SiftMomFinal final;
} moment_kinds[] = {
	{"stddev", SAGG_STDDEV_SAMP, SMF_STDDEV_SAMP},
	{"stddev_samp", SAGG_STDDEV_SAMP, SMF_STDDEV_SAMP},
	{"stddev_pop", SAGG_STDDEV_POP, SMF_STDDEV_POP},
	{"variance", SAGG_VAR_SAMP, SMF_VAR_SAMP},
	{"var_samp", SAGG_VAR_SAMP, SMF_VAR_SAMP},
	{"var_pop", SAGG_VAR_POP, SMF_VAR_POP},
};

static const struct
{
	const char *name;
	SiftAggKind	kind;
} bool_kinds[] = {
	{"bool_or", SAGG_BOOL_OR},
	{"bool_and", SAGG_BOOL_AND},
	{"every", SAGG_BOOL_AND},
};

bool
sift_agg_ext_kind(const char *name, Oid argtype, SiftAggKind *kind)
{
	if (argtype == FLOAT8OID || argtype == FLOAT4OID)
		for (int i = 0; i < lengthof(moment_kinds); i++)
			if (strcmp(name, moment_kinds[i].name) == 0)
			{
				*kind = moment_kinds[i].kind;
				return true;
			}
	if (argtype == BOOLOID)
		for (int i = 0; i < lengthof(bool_kinds); i++)
			if (strcmp(name, bool_kinds[i].name) == 0)
			{
				*kind = bool_kinds[i].kind;
				return true;
			}
	return false;
}

static SiftMomFinal
moment_final(SiftAggKind kind)
{
	for (int i = 0; i < lengthof(moment_kinds); i++)
		if (moment_kinds[i].kind == kind)
			return moment_kinds[i].final;
	Assert(false);
	return SMF_VAR_POP;
}

static void
count_row(AggAcc *acc, int64 key)
{
	if (acc->n > 0 && (int64) acc->v1 == key)
		return;
	if (acc->n++ == 0)
		acc->v0 = (uint64) key;
	acc->v1 = (uint64) key;
}

static void
merge_rows(AggAcc *d, const AggAcc *s)
{
	bool		after,
				before;

	if (s->n == 0)
		return;
	if (d->n == 0)
	{
		*d = *s;
		return;
	}
	after = d->v1 == s->v0;
	before = !after && s->v1 == d->v0;
	d->n += s->n - (after || before);
	if (before)
		d->v0 = s->v0;
	else
		d->v1 = s->v1;
}

/* Values wholly in the same accumulator bin can be summed without rounding or moving carries between bins. */
bool
group_sum_f64_batch(AggAcc *acc, const double *v, const uint64 *mask, uint16 n)
{
	int			bin = -1;
	uint32		r;

	AGG_FOR_EACH_ROW(mask, n, r)
	{
		uint64		bits;
		int			exp;
		int			top;
		int			shift;

		memcpy(&bits, &v[r], sizeof(bits));
		if ((bits << 1) == 0)
			continue;
		exp = (bits >> 52) & 0x7FF;
		if (exp == 0 || exp == 0x7FF)
			return false;
		top = (exp - 1 + 52) / SIFT_AGG_FSUM_BITS;
		shift = top * SIFT_AGG_FSUM_BITS - (exp - 1);
		if ((bin >= 0 && top != bin) || (bits & ((UINT64CONST(1) << shift) - 1)) != 0)
			return false;
		bin = top;
	}
	if (bin >= 0)
	{
		const double sum = sift_aggk->sum_f64_fast(v, mask, n, 0);
		int64		cols[3];

		if (bin > fsum_top(acc))
			fsum_raise(acc, bin);
		if (fsum_top(acc) - bin < 3)
		{
			fsum_cols(acc, cols);
			cols[fsum_top(acc) - bin] += (int64) ldexp(sum, 1074 - bin * SIFT_AGG_FSUM_BITS);
			fsum_set_cols(acc, cols);
		}
	}
	return true;
}

void *
sift_tarena_resize(SiftTextArena *ar, void *p, Size room, Size need)
{
	ar->cap = ar->cap - room + need;
	if (need == 0)
	{
		pfree(p);
		return NULL;
	}
	if (p != NULL)
		return repalloc(p, need);
	if (ar->chunks == NULL)
		ar->chunks = AllocSetContextCreate(ar->cx, "Sift aggregate state chunks", ALLOCSET_SMALL_SIZES);
	return MemoryContextAlloc(ar->chunks, need);
}

void
sift_tarena_reset(SiftTextArena *ar)
{
	if (ar->chunks != NULL)
		MemoryContextReset(ar->chunks);
	ar->cap = 0;
}

static char *
string_tail(SiftTextArena *ar, SiftTextSlot *s, const text *sep, uint32 len)
{
	const uint32 seplen = s->n == 0 || sep == NULL ? 0 : VARSIZE_ANY_EXHDR(sep);
	const Size	oldlen = s->v1;
	const Size	need = oldlen + seplen + len;
	const Size	room = (Size) s->pad >> 8;
	char	   *dst;

	if (need > MaxAllocSize - VARHDRSZ)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("string_agg result is over 1 GB"),
						errhint("Aggregate fewer rows per group or use shorter input values.")));
	if (need > Max(room, SIFT_TSLOT_INLINE_MAX))
	{
		const Size grow = Max(need, Min(MaxAllocSize - VARHDRSZ, room * 2));

		dst = sift_tarena_resize(ar, room != 0 ? (void *) (uintptr_t) s->v0 : NULL, room, grow);
		if (room == 0)
			memcpy(dst, &s->v0, oldlen);
		s->v0 = (uintptr_t) dst;
		s->pad = (int64) grow << 8;
	}
	else if (room == 0)
		s->pad = SIFT_TSLOT_INLINE;
	dst = (s->pad & SIFT_TSLOT_INLINE) ? (char *) &s->v0 : (char *) (uintptr_t) s->v0;
	if (seplen > 0)
		memcpy(dst + oldlen, VARDATA_ANY(sep), seplen);
	s->v1 = need;
	return dst + oldlen + seplen;
}

static void
string_append(SiftTextArena *ar, SiftTextSlot *d, const text *sep, const char *p, uint32 len, int64 n)
{
	memcpy(string_tail(ar, d, sep, len), p, len);
	d->n += n;
}

void
group_ext_fold_row(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r)
{
	switch (a->kind)
	{
		case SAGG_STDDEV_POP:
		case SAGG_STDDEV_SAMP:
		case SAGG_VAR_POP:
		case SAGG_VAR_SAMP:
			sift_mom_add((SiftMom *) acc, ((const double *) v->data)[r], osa_accum_fused());
			break;
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
			sift_bool_offer((SiftBoolAcc *) acc, a->kind == SAGG_BOOL_OR, int_at(v, r) != 0);
			break;
		case SAGG_PCT_CONT:
			sift_agg_pct_add(&g->tx, acc, ((const double *) v->data)[r]);
			break;
		case SAGG_COUNT_ROWS:
			count_row(acc, int_at(v, r));
			break;
		case SAGG_STRING_AGG:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[r];

				string_append(&g->tx, (SiftTextSlot *) acc, a->sep, (const char *) sift_strview_bytes(s), s->len, 1);
			}
			break;
		default:
			{
				const SiftStrView *s = &((const SiftStrView *) v->data)[r];

				sift_tslot_offer(&g->tx, (SiftTextSlot *) acc, a->kind == SAGG_MIN, (const char *) sift_strview_bytes(s), s->len, NULL, NULL);
			}
	}
}

void
group_ext_plain(SiftAggGroup *g, const SiftAggCall *a, AggAcc *acc, const SiftVec *v, const uint64 *take, uint16 n_raw)
{
	const bool	sorted = a->kind == SAGG_PCT_CONT && g->budget != UINT64_MAX;

	for (uint16 r = 0; r < n_raw; r++)
		if (((take[r >> 6] >> (r & 63)) & 1) && is_valid(v, r))
		{
			if (sorted)
				sift_agg_pct_add_sorted(&g->tx, acc, ((const double *) v->data)[r], g->pct_kb);
			else
				group_ext_fold_row(g, a, acc, v, r);
		}
}

void
group_ext_merge_text(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s, const char *bytes)
{
	if (s->n == 0)
		return;
	if (a->kind == SAGG_STRING_AGG)
		string_append(&g->tx, (SiftTextSlot *) d, a->sep, bytes, (uint32) s->v1, s->n);
	else
	{
		sift_tslot_offer(&g->tx, (SiftTextSlot *) d, a->kind == SAGG_MIN, bytes, (uint32) s->v1, NULL, NULL);
		d->n += s->n - 1;
	}
}

void
group_ext_merge(SiftAggGroup *g, const SiftAggCall *a, AggAcc *d, const AggAcc *s)
{
	switch (a->kind)
	{
		case SAGG_STDDEV_POP:
		case SAGG_STDDEV_SAMP:
		case SAGG_VAR_POP:
		case SAGG_VAR_SAMP:
			sift_mom_merge((SiftMom *) d, (const SiftMom *) s);
			break;
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
			sift_bool_merge((SiftBoolAcc *) d, (const SiftBoolAcc *) s, a->kind == SAGG_BOOL_OR);
			break;
		case SAGG_PCT_CONT:
			sift_agg_pct_merge(d, s);
			break;
		case SAGG_COUNT_ROWS:
			merge_rows(d, s);
			break;
		case SAGG_STRING_AGG:
			if (s->n > 0)
			{
				uint32		len = (uint32) s->v1;
				char	   *tail = string_tail(&g->tx, (SiftTextSlot *) d, a->sep, len);
				const char *bytes = sift_tslot_bytes((const SiftTextSlot *) s, &len);

				memcpy(tail, bytes, len);
				d->n += s->n;
			}
			break;
		default:
			if (s->n != 0)
			{
				uint32		len;
				const char *bytes = sift_tslot_bytes((const SiftTextSlot *) s, &len);

				group_ext_merge_text(g, a, d, s, bytes);
			}
	}
}

Datum
group_ext_datum(const SiftAggGroup *g, const SiftAggCall *a, const AggAcc *acc, bool *isnull)
{
	double		x = 0.0;

	if (a->kind == SAGG_COUNT_ROWS)
	{
		*isnull = false;
		return Int64GetDatum(acc->n);
	}
	*isnull = acc->n == 0;
	if (*isnull)
		return (Datum) 0;
	switch (a->kind)
	{
		case SAGG_STDDEV_POP:
		case SAGG_STDDEV_SAMP:
		case SAGG_VAR_POP:
		case SAGG_VAR_SAMP:
			if (((const SiftMom *) acc)->flags & SIFT_MOM_OVERFLOW)
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("value out of range: overflow")));
			*isnull = !sift_mom_final(moment_final(a->kind), (const SiftMom *) acc, &x);
			return *isnull ? (Datum) 0 : Float8GetDatum(x);
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
			return BoolGetDatum(((const SiftBoolAcc *) acc)->v != 0);
		case SAGG_PCT_CONT:
			return Float8GetDatum(sift_agg_pct_final((AggAcc *) acc, a->frac));
		default:
			{
				uint32		len = 0;
				const char *p = sift_tslot_bytes((const SiftTextSlot *) acc, &len);

				Assert(sift_agg_class(a->arg.typid) == SAGG_C_TEXT);
				return PointerGetDatum(cstring_to_text_with_len(p, len));
			}
	}
}
