/*
 * col/f2/agg/scope/dim_run.c - executor for scope summary dimension filtering, grouping,
 * multi-column rollups, and small-dimension join composition (`JOIN dims`).
 */
/* check-memory: allow-allocs bounded to <= SIFT_SCOPE_DIM_JOIN_MAX_KEYS join keys and <= SIFT_SCOPE_ROLLUP_TUPLES groups */
#include "postgres.h"

#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/int.h"
#include "core/cmp.h"

typedef struct DimAggAcc
{
	uint64		cnt;
	SiftCI128	sum;
	double		sum_f;
} DimAggAcc;

typedef struct DimGroupBucket
{
	int64		gkey;
	bool		has_rows;
	DimAggAcc  *aggs;
} DimGroupBucket;

static inline Size
rec_size(const SiftScopeShape *s, uint32 nk)
{
	return (Size) (nk + 1) * sizeof(int64) +
		(Size) s->nmeas * (sizeof(SiftScopeGroupM) + (s->minmax ? sizeof(SiftScopeGroupExt) : 0));
}

static bool
int64_of_datum(Oid typid, Datum d, int64 *out)
{
	switch (typid)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
			*out = DatumGetInt64(d);
			return true;
		default:
			return false;
	}
}

static bool
sorted_has_i64(const int64 *a, int n, int64 key)
{
	int			lo = 0, hi = n;

	while (lo < hi)
	{
		const int	mid = lo + (hi - lo) / 2;

		if (a[mid] == key)
			return true;
		if (a[mid] < key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static bool
prepare_one_dim_join(PlanState *dps, int64 **keys_out, int *nkeys_out)
{
	int64	   *keys = palloc(SIFT_SCOPE_DIM_JOIN_MAX_KEYS * sizeof(int64));
	int			n = 0, u = 0;

	for (;;)
	{
		TupleTableSlot *slot = sift_f2_scope_child_next(dps);
		bool		isnull = false;
		Datum		d;
		Oid			typid;
		int64		v;

		CHECK_FOR_INTERRUPTS();
		if (TupIsNull(slot))
			break;
		d = slot_getattr(slot, 1, &isnull);
		typid = TupleDescAttr(slot->tts_tupleDescriptor, 0)->atttypid;
		if (isnull)
			continue;
		if (!int64_of_datum(typid, d, &v) || n >= SIFT_SCOPE_DIM_JOIN_MAX_KEYS)
			return false;
		keys[n++] = v;
	}
	if (n > 1)
		qsort(keys, n, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < n; i++)
		if (u == 0 || keys[u - 1] != keys[i])
			keys[u++] = keys[i];
	*keys_out = keys;
	*nkeys_out = u;
	return true;
}

bool
sift_f2_scope_dim_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc, SiftScopeDimExec *dx)
{
	memset(dx, 0, sizeof(*dx));
	for (int k = 0; k < sp->ndim_joins; k++)
	{
		if (1 + k >= list_length(css->custom_ps))
			return false;
		if (!prepare_one_dim_join((PlanState *) list_nth(css->custom_ps, 1 + k), &dx->join_keys[k], &dx->njoin_keys[k]))
			return false;
	}
	for (int f = 0; f < sp->ndim_filters; f++)
	{
		const ScopeDimFilter *flt = &sp->dim_filters[f];

		if (flt->op == SDFLT_EQ_STR)
		{
			const char *s = strVal(list_nth(sp->dim_strs, flt->str_idx));
			const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

			if (code >= 0)
			{
				dx->str_code[f] = code;
				dx->str_missing[f] = false;
			}
			else
			{
				dx->str_code[f] = -1;
				dx->str_missing[f] = true;
			}
		}
	}
	sift_f2_scope_dim_sets_prepare(css, sp, sc, dx);
	dx->prepared = true;
	dx->ok = true;
	return true;
}

static SiftI128
i128_of(SiftCI128 v)
{
	return (SiftI128) {.lo = (uint64) v,.hi = (int64) (v >> 64)};
}

static Datum
dim_agg_datum(const SiftAggCall *a, const DimAggAcc *acc, bool *isnull)
{
	*isnull = false;
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
		return Int64GetDatum((int64) acc->cnt);
	if (acc->cnt == 0)
	{
		*isnull = true;
		return (Datum) 0;
	}
	if (sift_agg_class(a->arg.typid) == SAGG_C_F64)
	{
		const double v = a->kind == SAGG_AVG ? acc->sum_f / (double) acc->cnt : acc->sum_f;

		return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
	}
	if (a->kind == SAGG_SUM)
	{
		if (a->restype == INT8OID && (acc->sum > PG_INT64_MAX || acc->sum < PG_INT64_MIN))
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		return a->restype == INT8OID ? Int64GetDatum((int64) acc->sum) : sift_agg_scaled_numeric(i128_of(acc->sum), a->arg.scale);
	}
	return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(i128_of(acc->sum), a->arg.scale), NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
}

static Datum
dim_group_datum(const ScopeSpec *sp, const SiftF2Scope *sc, int64 gkey, bool *isnull)
{
	const SiftScopeDimKind kind = (SiftScopeDimKind) sc->meta.dim_desc[sp->group_dim].kind;

	*isnull = false;
	if (kind == SIFT_SDIM_DICT)
	{
		char	   *owned = NULL;
		uint32		len = 0;
		const char *s;
		Datum		res;

		if (gkey == SIFT_SCOPE_DIM_DICT_NULL)
		{
			*isnull = true;
			return (Datum) 0;
		}
		s = sift_scope_dict_get(&sc->meta, (uint32) gkey, &len, &owned);
		if (s == NULL)
		{
			*isnull = true;
			return (Datum) 0;
		}
		res = PointerGetDatum(cstring_to_text_with_len(s, (int) len));
		if (owned != NULL)
			pfree(owned);
		return res;
	}
	if (gkey == SIFT_SCOPE_DIM_NULL)
	{
		*isnull = true;
		return (Datum) 0;
	}
	switch (sp->group_dim_type)
	{
		case BOOLOID:
			return BoolGetDatum(gkey != 0);
		case INT2OID:
			return Int16GetDatum((int16) gkey);
		case INT4OID:
			return Int32GetDatum((int32) gkey);
		default:
			return Int64GetDatum(gkey);
	}
}

static void
emit_bucket(const ScopeSpec *sp, const SiftF2Scope *sc, Datum key, int32 month,
			const DimGroupBucket *b, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];

		if (c == SCOPE_COL_KEY)
			v[i] = key;
		else if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, SCOPE_GRAIN_MONTH, month);
		else if (c == SCOPE_COL_DIM)
			v[i] = dim_group_datum(sp, sc, b->gkey, &n[i]);
		else
			v[i] = dim_agg_datum(&sp->agg[c], &b->aggs[c], &n[i]);
	}
	emit(arg, v, n);
}

static bool
cell_matches_filters(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
					 const int64 *keys, const int *dim_slot, bool *inexact)
{
	for (int f = 0; f < sp->ndim_filters; f++)
	{
		const ScopeDimFilter *flt = &sp->dim_filters[f];
		const int64 v = keys[dim_slot[flt->dim]];
		const SiftScopeDimKind kind = (SiftScopeDimKind) sc->meta.dim_desc[flt->dim].kind;
		bool		match = false;

		switch ((ScopeDimFilterOp) flt->op)
		{
			case SDFLT_EQ_INT:
				if (v == SIFT_SCOPE_DIM_NULL)
					return false;
				match = (v == flt->ival) ^ (flt->neg != 0);
				break;
			case SDFLT_EQ_STR:
				if (v == SIFT_SCOPE_DIM_DICT_NULL)
					return false;
				if (v == SIFT_SCOPE_DIM_DICT_UNSEEN && dx->str_missing[f])
				{
					*inexact = true;
					return false;
				}
				if (dx->str_missing[f])
					match = (flt->neg != 0);
				else
					match = (v == dx->str_code[f]) ^ (flt->neg != 0);
				break;
			case SDFLT_KEY_EXISTS:
				if (v == SIFT_SCOPE_DIM_NULL)
					return false;
				match = ((v != 0) == (flt->ival != 0)) ^ (flt->neg != 0);
				break;
			case SDFLT_ARR_FLAG_HAS:
				match = (((v & flt->ival) != 0) ^ (flt->neg != 0));
				break;
			case SDFLT_JOIN_KEYS:
				if (v == SIFT_SCOPE_DIM_NULL)
					return false;
				match = sorted_has_i64(dx->join_keys[flt->ival], dx->njoin_keys[flt->ival], v);
				break;
			case SDFLT_IS_NULL:
				match = (kind == SIFT_SDIM_DICT ? v == SIFT_SCOPE_DIM_DICT_NULL : v == SIFT_SCOPE_DIM_NULL);
				break;
			case SDFLT_IS_NOT_NULL:
				match = (kind == SIFT_SDIM_DICT ? v != SIFT_SCOPE_DIM_DICT_NULL : v != SIFT_SCOPE_DIM_NULL);
				break;
			case SDFLT_IN_SET:
				match = sift_f2_scope_dim_set_match(&dx->sets[f], flt->neg != 0, kind, v, inexact);
				break;
		}
		if (!match)
			return false;
	}
	return true;
}

static void
accumulate_cell(const ScopeSpec *sp, const int64 *keys, const int *dim_slot,
				uint64 cnt, const SiftScopeGroupM *gm, DimGroupBucket *b)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->fclause & SCOPE_FCLAUSE_ARR_FLAG)
		{
			const int	ad = (a->fclause >> 4) & 0x7;
			const int	bit = a->fclause & 0x7;
			const bool	neg = ((a->fclause >> 3) & 1) != 0;
			const bool	has = ((keys[dim_slot[ad]] >> bit) & 1) != 0;

			if (has == neg)
				continue;
		}
		if (a->kind == SAGG_COUNT_STAR)
			b->aggs[j].cnt += cnt;
		else
		{
			const SiftScopeGroupM *m = &gm[a->arg.attno];

			b->aggs[j].cnt += m->nn;
			if (sift_agg_class(a->arg.typid) == SAGG_C_F64)
				b->aggs[j].sum_f += m->sum_f;
			else
				b->aggs[j].sum += m->sum;
		}
	}
}

static DimGroupBucket *
find_or_add_bucket(DimGroupBucket *buckets, uint32 *nb, uint32 *ht, uint32 ht_mask, int64 gkey, int naggs)
{
	uint32		h = (uint32) (((uint64) gkey * UINT64_C(11400714819323198485)) >> 32) & ht_mask;

	while (ht[h] != 0)
	{
		DimGroupBucket *b = &buckets[ht[h] - 1];

		if (b->gkey == gkey)
			return b;
		h = (h + 1) & ht_mask;
	}
	{
		DimGroupBucket *b = &buckets[*nb];

		b->gkey = gkey;
		b->has_rows = false;
		b->aggs = palloc0(Max(naggs, 1) * sizeof(DimAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

void
sift_f2_scope_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
					   const SiftScopeCubeAcc *cube, Datum key, int32 month,
					   SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const SiftScopeDim *sd;
	uint8		rdims[SIFT_SCOPE_RDIMS_CAP];
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	uint32		nk;
	Size		rsz;

	if (cube->row_count == 0)
	{
		if (!sp->by_key && !sp->by_month && sp->group_dim < 0 && !sp->grouped_const)
		{
			DimGroupBucket zero = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(DimAggAcc))};

			emit_bucket(sp, sc, key, month, &zero, emit, arg);
		}
		return;
	}
	if (sp->use_rollup >= 0)
	{
		if ((uint32) sp->use_rollup >= cube->shape.nrollups)
		{
			*inexact = true;
			return;
		}
		sd = &cube->rollup[sp->use_rollup];
		nk = sd->nk;
		for (uint32 i = 0; i < nk; i++)
			rdims[i] = cube->shape.rollup[sp->use_rollup].dim[i];
	}
	else
	{
		const int	d = pg_rightmost_one_pos32(sp->dim_mask);

		if ((uint32) d >= cube->shape.ndims)
		{
			*inexact = true;
			return;
		}
		sd = &cube->dim[d];
		nk = 1;
		rdims[0] = (uint8) d;
	}
	if (sd->overflow)
	{
		*inexact = true;
		return;
	}
	for (int d = 0; d < SIFT_SCOPE_DIMS_CAP; d++)
		dim_slot[d] = -1;
	for (uint32 i = 0; i < nk; i++)
		dim_slot[rdims[i]] = (int) i;
	for (int f = 0; f < sp->ndim_filters; f++)
		if (dim_slot[sp->dim_filters[f].dim] < 0)
		{
			*inexact = true;
			return;
		}
	if (sp->group_dim >= 0 && dim_slot[sp->group_dim] < 0)
	{
		*inexact = true;
		return;
	}
	for (int j = 0; j < sp->naggs; j++)
		if ((sp->agg[j].fclause & SCOPE_FCLAUSE_ARR_FLAG) && dim_slot[(sp->agg[j].fclause >> 4) & 0x7] < 0)
		{
			*inexact = true;
			return;
		}

	rsz = rec_size(&cube->shape, nk);
	if (sp->group_dim < 0)
	{
		DimGroupBucket single = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(DimAggAcc))};

		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const char *rec = sd->groups + (Size) i * rsz;
			const int64 *keys = (const int64 *) rec;
			const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));
			const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));

			CHECK_FOR_INTERRUPTS();
			if (cnt == 0)
				continue;
			if (!cell_matches_filters(sp, sc, dx, keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			accumulate_cell(sp, keys, dim_slot, cnt, gm, &single);
		}
		if (single.has_rows || (!sp->by_key && !sp->by_month && !sp->grouped_const))
			emit_bucket(sp, sc, key, month, &single, emit, arg);
		return;
	}

	{
		const int	gslot = dim_slot[sp->group_dim];
		const bool	gdict = sc->meta.dim_desc[sp->group_dim].kind == SIFT_SDIM_DICT;
		uint32		ht_cap = 16;
		uint32	   *ht;
		DimGroupBucket *buckets = palloc(Max(sd->ngroups, 1) * sizeof(DimGroupBucket));
		uint32		nb = 0;

		while (ht_cap < sd->ngroups * 2)
			ht_cap *= 2;
		ht = palloc0(ht_cap * sizeof(uint32));
		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const char *rec = sd->groups + (Size) i * rsz;
			const int64 *keys = (const int64 *) rec;
			const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));
			const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));
			DimGroupBucket *b;

			CHECK_FOR_INTERRUPTS();
			if (cnt == 0)
				continue;
			if (gdict && keys[gslot] == SIFT_SCOPE_DIM_DICT_UNSEEN)
			{
				*inexact = true;
				return;
			}
			if (!cell_matches_filters(sp, sc, dx, keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			b = find_or_add_bucket(buckets, &nb, ht, ht_cap - 1, keys[gslot], sp->naggs);
			accumulate_cell(sp, keys, dim_slot, cnt, gm, b);
		}
		for (uint32 i = 0; i < nb; i++)
			if (buckets[i].has_rows)
				emit_bucket(sp, sc, key, month, &buckets[i], emit, arg);
	}
}
