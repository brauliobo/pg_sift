/*
 * col/f2/agg/scope/run_ext.c - scope summary dimension filtering, grouping, multi-column rollups,
 * small-dimension join composition, and extended runtime emission (FILTER WHERE dim, JOIN dims GROUP BY d.name,
 * and numeric/float8 cross-type cast emission over INT/F8 leaves).
 */
/* check-memory: allow-allocs bounded to small dim tables (<= 4096 rows), cube rollup groups, and time buckets */
#include "postgres.h"

#include <math.h>
#include <stdlib.h>

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/datum.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"

#define SIFT_SCOPE_DIM_EXT_MAX_KEYS 4096

typedef struct DimAggAcc
{
	uint64		cnt;
	SiftCI128	sum;
	double		sum_f;
} DimAggAcc;

typedef struct DimBucket
{
	int64		gkey;
	Datum		out_val;
	bool		out_isnull;
	bool		has_rows;
	DimAggAcc  *aggs;
} DimBucket;

typedef struct ExtDimOrder
{
	int64		pk;
	int			row;
} ExtDimOrder;

static inline Size
dim_rec_size(const SiftScopeShape *s, uint32 nk)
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
	int			lo = 0,
				hi = n;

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

bool
sift_f2_scope_dim_ext_needed(CustomScanState *css, const ScopeSpec *sp)
{
	if (!sp->has_dim_usage)
		return false;
	for (int k = 0; k < sp->ndim_joins; k++)
	{
		if (1 + k < list_length(css->custom_ps))
		{
			PlanState  *dps = (PlanState *) list_nth(css->custom_ps, 1 + k);
			TupleDesc	td = ExecGetResultType(dps);

			if (td != NULL && td->natts >= 2)
				return true;
		}
	}
	for (int j = 0; j < sp->naggs; j++)
	{
		if ((sp->agg[j].fclause & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0)
			return true;
		if (sp->agg[j].kind != SAGG_COUNT_STAR &&
			(sp->agg[j].arg.typid == NUMERICOID || sp->agg[j].restype == NUMERICOID ||
			 sift_agg_class(sp->agg[j].restype) == SAGG_C_F64))
			return true;
	}
	return false;
}

static int
ext_dim_order_cmp(const void *a, const void *b)
{
	const int64 x = ((const ExtDimOrder *) a)->pk;
	const int64 y = ((const ExtDimOrder *) b)->pk;

	return (x > y) - (x < y);
}

static bool
prepare_one_dim_join(PlanState *dps, const ScopeSpec *sp, int64 **keys_out, int *nkeys_out,
					 SiftScopeDimExt *ext, int join_idx)
{
	const int	max_keys = ext != NULL ? SIFT_SCOPE_DIM_EXT_MAX_KEYS : SIFT_SCOPE_DIM_JOIN_MAX_KEYS;
	int			n_flt = 0;
	TupleDesc	td = ext != NULL ? ExecGetResultType(dps) : NULL;
	const int	natts = td != NULL ? td->natts : 1;
	bool		has_out = false;
	int			flt_base = 2;
	int64	   *keys = palloc((Size) max_keys * sizeof(int64));
	ExtDimOrder *ord = NULL;
	Datum	   *vals = NULL;
	bool	   *nulls = NULL;
	bool	  **row_match = NULL;
	int64	  **fkeys = NULL;
	int		   *fn = NULL;
	int			n = 0,
				u = 0;

	if (ext != NULL)
	{
		for (int j = 0; j < sp->naggs; j++)
		{
			const int	fc = sp->agg[j].fclause;

			if ((fc & SCOPE_FCLAUSE_DIM_TAG_MASK) == SCOPE_FCLAUSE_DIM_JOIN_FLT && SCOPE_FCLAUSE_DIM_NEG(fc) == join_idx)
				n_flt = Max(n_flt, SCOPE_FCLAUSE_DIM_IDX(fc) + 1);
		}
		if (natts < 1 + n_flt || natts > 2 + n_flt)
			return false;
		has_out = (natts == 2 + n_flt);
		flt_base = has_out ? 3 : 2;
		ord = palloc((Size) max_keys * sizeof(ExtDimOrder));
		if (has_out)
		{
			Form_pg_attribute attr = TupleDescAttr(td, 1);
			TypeCacheEntry *tc = lookup_type_cache(attr->atttypid, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

			if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
				return false;
			vals = palloc((Size) max_keys * sizeof(Datum));
			nulls = palloc0((Size) max_keys * sizeof(bool));
			ext->out_join_idx = join_idx;
			ext->out_type = attr->atttypid;
			ext->out_typlen = attr->attlen;
			ext->out_typbyval = attr->attbyval;
			ext->out_eq = &tc->eq_opr_finfo;
			ext->out_hash = &tc->hash_proc_finfo;
		}
		if (n_flt > 0)
		{
			row_match = palloc(n_flt * sizeof(bool *));
			fkeys = palloc(n_flt * sizeof(int64 *));
			fn = palloc0(n_flt * sizeof(int));
			for (int s = 0; s < n_flt; s++)
			{
				row_match[s] = palloc0((Size) max_keys * sizeof(bool));
				fkeys[s] = palloc((Size) max_keys * sizeof(int64));
			}
		}
	}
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
		if (!int64_of_datum(typid, d, &v) || n >= max_keys)
			return false;
		keys[n] = v;
		if (ord != NULL)
			ord[n] = (ExtDimOrder) {.pk = v,.row = n};
		if (has_out)
		{
			bool		onull = false;
			Datum		od = slot_getattr(slot, 2, &onull);

			nulls[n] = onull;
			vals[n] = onull ? (Datum) 0 : datumCopy(od, ext->out_typbyval, ext->out_typlen);
		}
		for (int s = 0; s < n_flt; s++)
		{
			bool		fnull = false;
			Datum		fd = slot_getattr(slot, flt_base + s, &fnull);

			row_match[s][n] = (!fnull && DatumGetBool(fd));
		}
		n++;
	}
	if (has_out)
	{
		uint32		cap = 16;

		while (cap < (uint32) Max(n, 1) * 2)
			cap *= 2;
		ext->pk_mask = cap - 1;
		ext->pk_keys = palloc(cap * sizeof(int64));
		ext->pk_used = palloc0(cap * sizeof(uint8));
		ext->pk_vals = palloc0(cap * sizeof(Datum));
		ext->pk_nulls = palloc0(cap * sizeof(bool));
		for (int i = 0; i < n; i++)
		{
			uint32		h = (uint32) sift_fmix64((uint64) keys[i]) & ext->pk_mask;

			while (ext->pk_used[h] && ext->pk_keys[h] != keys[i])
				h = (h + 1) & ext->pk_mask;
			ext->pk_used[h] = 1;
			ext->pk_keys[h] = keys[i];
			ext->pk_vals[h] = vals[i];
			ext->pk_nulls[h] = nulls[i];
		}
	}
	if (ext == NULL)
	{
		if (n > 1)
			qsort(keys, n, sizeof(int64), sift_cmp_i64);
		for (int i = 0; i < n; i++)
			if (u == 0 || keys[u - 1] != keys[i])
				keys[u++] = keys[i];
	}
	else
	{
		if (n > 1)
			qsort(ord, n, sizeof(ExtDimOrder), ext_dim_order_cmp);
		for (int i = 0; i < n; i++)
		{
			const int64 pk = ord[i].pk;
			const int	row = ord[i].row;

			if (u == 0 || keys[u - 1] != pk)
				keys[u++] = pk;
			for (int s = 0; s < n_flt; s++)
				if (row_match[s][row] && (fn[s] == 0 || fkeys[s][fn[s] - 1] != pk))
					fkeys[s][fn[s]++] = pk;
		}
		ext->njoin_flt[join_idx] = n_flt;
		ext->join_flt_keys[join_idx] = fkeys;
		ext->join_flt_nkeys[join_idx] = fn;
	}
	*keys_out = keys;
	*nkeys_out = u;
	return true;
}

static bool
dim_prepare_common(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
				   SiftScopeDimExec *dx, SiftScopeDimExt *ext)
{
	memset(dx, 0, sizeof(*dx));
	if (ext != NULL)
	{
		memset(ext, 0, sizeof(*ext));
		ext->use_ext = true;
		ext->out_join_idx = -1;
	}
	for (int k = 0; k < sp->ndim_joins; k++)
	{
		if (1 + k >= list_length(css->custom_ps))
			return false;
		if (!prepare_one_dim_join((PlanState *) list_nth(css->custom_ps, 1 + k), sp,
								  &dx->join_keys[k], &dx->njoin_keys[k], ext, k))
			return false;
	}
	for (int f = 0; f < sp->ndim_filters; f++)
	{
		const ScopeDimFilter *flt = &sp->dim_filters[f];

		if (flt->op == SDFLT_EQ_STR)
		{
			const char *s = strVal(list_nth(sp->dim_strs, flt->str_idx));
			const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

			dx->str_code[f] = code >= 0 ? code : -1;
			dx->str_missing[f] = code < 0;
		}
	}
	sift_f2_scope_dim_sets_prepare(css, sp, sc, dx);
	if (ext != NULL)
	{
		ext->fclause_code = palloc0(Max(sp->naggs, 1) * sizeof(int64));
		ext->fclause_missing = palloc0(Max(sp->naggs, 1) * sizeof(bool));
		for (int j = 0; j < sp->naggs; j++)
		{
			const int	fc = sp->agg[j].fclause;
			const int	tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;

			if (tag == SCOPE_FCLAUSE_DIM_EQ_STR)
			{
				const char *s = strVal(list_nth(sp->dim_strs, SCOPE_FCLAUSE_DIM_IDX(fc)));
				const int64 code = sift_scope_dict_find(&sc->meta, s, (uint32) strlen(s));

				ext->fclause_code[j] = code >= 0 ? code : -1;
				ext->fclause_missing[j] = code < 0;
			}
			else if (tag == SCOPE_FCLAUSE_DIM_EQ_INT)
				ext->fclause_code[j] = pg_strtoint64(strVal(list_nth(sp->dim_strs, SCOPE_FCLAUSE_DIM_IDX(fc))));
		}
	}
	dx->prepared = true;
	dx->ok = true;
	return true;
}

bool
sift_f2_scope_dim_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc, SiftScopeDimExec *dx)
{
	return dim_prepare_common(css, sp, sc, dx, NULL);
}

bool
sift_f2_scope_dim_ext_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
							  SiftScopeDimExec *dx, SiftScopeDimExt *ext)
{
	return dim_prepare_common(css, sp, sc, dx, ext);
}

static inline SiftI128
i128_of(SiftCI128 v)
{
	return (SiftI128) {.lo = (uint64) v,.hi = (int64) (v >> 64)};
}

static Datum
dim_agg_datum(const SiftAggCall *a, const DimAggAcc *acc, bool stored_float, bool *isnull)
{
	*isnull = false;
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
		return Int64GetDatum((int64) acc->cnt);
	if (acc->cnt == 0)
	{
		*isnull = true;
		return (Datum) 0;
	}
	if (stored_float)
	{
		if (a->restype == NUMERICOID)
		{
			Datum		sum_num = DirectFunctionCall1(float8_numeric, Float8GetDatum(acc->sum_f));

			return a->kind == SAGG_SUM ? sum_num :
				DirectFunctionCall2(numeric_div, sum_num, NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
		}
		{
			const double v = a->kind == SAGG_AVG ? acc->sum_f / (double) acc->cnt : acc->sum_f;

			return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
		}
	}
	if (sift_agg_class(a->restype) == SAGG_C_F64)
	{
		double		v = (double) acc->sum;

		if (a->arg.scale > 0)
			v /= pow(10.0, a->arg.scale);
		if (a->kind == SAGG_AVG)
			v /= (double) acc->cnt;
		return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
	}
	if (a->kind == SAGG_SUM)
	{
		if (a->restype == INT8OID && (acc->sum > PG_INT64_MAX || acc->sum < PG_INT64_MIN))
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		return a->restype == INT8OID ? Int64GetDatum((int64) acc->sum) : sift_agg_scaled_numeric(i128_of(acc->sum), a->arg.scale);
	}
	return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(i128_of(acc->sum), a->arg.scale),
							   NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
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

		if (gkey == SIFT_SCOPE_DIM_DICT_NULL ||
			(s = sift_scope_dict_get(&sc->meta, (uint32) gkey, &len, &owned)) == NULL)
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
dim_emit_bucket(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				SiftScopeShape shape, Datum key, int32 bucket, ScopeTimeGrain grain,
				const DimBucket *b, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];

		if (c == SCOPE_COL_KEY)
			v[i] = key;
		else if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, grain, bucket);
		else if (c == SCOPE_COL_DIM)
		{
			if (ext != NULL && ext->out_join_idx >= 0)
			{
				n[i] = b->out_isnull;
				v[i] = b->out_val;
			}
			else
				v[i] = dim_group_datum(sp, sc, b->gkey, &n[i]);
		}
		else
		{
			const SiftAggCall *a = &sp->agg[c];
			const bool	sf = a->kind != SAGG_COUNT_STAR &&
				(ext != NULL ? (((shape.float_meas >> a->arg.attno) & 1) != 0) : sift_agg_class(a->arg.typid) == SAGG_C_F64);

			v[i] = dim_agg_datum(a, &b->aggs[c], sf, &n[i]);
		}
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
				match = dx->str_missing[f] ? (flt->neg != 0) : ((v == dx->str_code[f]) ^ (flt->neg != 0));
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

static bool
agg_filter_matches(const SiftF2Scope *sc, const SiftScopeDimExt *ext, int j, int fc,
				   const int64 *keys, const int *dim_slot, bool *inexact)
{
	if (fc & SCOPE_FCLAUSE_ARR_FLAG)
	{
		const int	ad = (fc >> 4) & 0x7;
		const int	bit = fc & 0x7;
		const bool	neg = ((fc >> 3) & 1) != 0;
		const bool	has = ((keys[dim_slot[ad]] >> bit) & 1) != 0;

		return has != neg;
	}
	if (ext != NULL && (fc & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0)
	{
		const int	tag = fc & SCOPE_FCLAUSE_DIM_TAG_MASK;
		const int	d = SCOPE_FCLAUSE_DIM_DIM(fc);
		const bool	neg = SCOPE_FCLAUSE_DIM_NEG(fc) != 0;
		const int64 v = keys[dim_slot[d]];
		const SiftScopeDimKind kind = (SiftScopeDimKind) sc->meta.dim_desc[d].kind;

		if (tag == SCOPE_FCLAUSE_DIM_EQ_STR)
		{
			if (v == SIFT_SCOPE_DIM_DICT_NULL)
				return false;
			if (v == SIFT_SCOPE_DIM_DICT_UNSEEN && ext->fclause_missing[j])
			{
				*inexact = true;
				return false;
			}
			return ext->fclause_missing[j] ? neg : ((v == ext->fclause_code[j]) != neg);
		}
		if (tag == SCOPE_FCLAUSE_DIM_EQ_INT)
			return v != SIFT_SCOPE_DIM_NULL && (v == ext->fclause_code[j]) != neg;
		if (tag == SCOPE_FCLAUSE_DIM_NULL)
		{
			const bool	is_null = (kind == SIFT_SDIM_DICT ? v == SIFT_SCOPE_DIM_DICT_NULL : v == SIFT_SCOPE_DIM_NULL);

			return neg ? !is_null : is_null;
		}
		if (tag == SCOPE_FCLAUSE_DIM_KEY_EX)
			return v != SIFT_SCOPE_DIM_NULL && (v != 0) != neg;
		if (tag == SCOPE_FCLAUSE_DIM_JOIN_FLT)
		{
			const int	jk = SCOPE_FCLAUSE_DIM_NEG(fc);
			const int	slot = SCOPE_FCLAUSE_DIM_IDX(fc);

			if (v == SIFT_SCOPE_DIM_NULL || jk >= SCOPE_DIM_JOINS_MAX || slot >= ext->njoin_flt[jk])
				return false;
			return sorted_has_i64(ext->join_flt_keys[jk][slot], ext->join_flt_nkeys[jk][slot], v);
		}
	}
	return true;
}

static void
dim_accumulate(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext, SiftScopeShape shape,
			   const int64 *keys, const int *dim_slot, uint64 cnt, const SiftScopeGroupM *gm,
			   DimBucket *b, bool *inexact)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->fclause != 0 && !agg_filter_matches(sc, ext, j, a->fclause, keys, dim_slot, inexact))
		{
			if (*inexact)
				return;
			continue;
		}
		if (a->kind == SAGG_COUNT_STAR)
			b->aggs[j].cnt += cnt;
		else
		{
			const SiftScopeGroupM *m = &gm[a->arg.attno];
			const bool	sf = ext != NULL ? (((shape.float_meas >> a->arg.attno) & 1) != 0) : sift_agg_class(a->arg.typid) == SAGG_C_F64;

			b->aggs[j].cnt += m->nn;
			if (sf)
				b->aggs[j].sum_f += m->sum_f;
			else
				b->aggs[j].sum += m->sum;
		}
	}
}

static bool
ext_pk_lookup(const SiftScopeDimExt *ext, int64 pk, Datum *val_out, bool *null_out)
{
	uint32		h = (uint32) sift_fmix64((uint64) pk) & ext->pk_mask;

	while (ext->pk_used[h])
	{
		if (ext->pk_keys[h] == pk)
		{
			*val_out = ext->pk_vals[h];
			*null_out = ext->pk_nulls[h];
			return true;
		}
		h = (h + 1) & ext->pk_mask;
	}
	return false;
}

static DimBucket *
find_bucket_i64(DimBucket *buckets, uint32 *nb, uint32 *ht, uint32 ht_mask, int64 gkey, int naggs)
{
	uint32		h = (uint32) sift_fmix64((uint64) gkey) & ht_mask;

	while (ht[h] != 0)
	{
		DimBucket  *b = &buckets[ht[h] - 1];

		if (b->gkey == gkey)
			return b;
		h = (h + 1) & ht_mask;
	}
	{
		DimBucket  *b = &buckets[*nb];

		b->gkey = gkey;
		b->has_rows = false;
		b->aggs = palloc0(Max(naggs, 1) * sizeof(DimAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

static DimBucket *
find_bucket_datum(const SiftScopeDimExt *ext, DimBucket *buckets, uint32 *nb, uint32 *ht, uint32 ht_mask,
				  Datum val, bool isnull, int naggs)
{
	uint32		h = (isnull ? UINT32_C(0x9e3779b9) : DatumGetUInt32(FunctionCall1Coll(ext->out_hash, DEFAULT_COLLATION_OID, val))) & ht_mask;

	while (ht[h] != 0)
	{
		DimBucket  *b = &buckets[ht[h] - 1];

		if (b->out_isnull == isnull &&
			(isnull || DatumGetBool(FunctionCall2Coll(ext->out_eq, DEFAULT_COLLATION_OID, b->out_val, val))))
			return b;
		h = (h + 1) & ht_mask;
	}
	{
		DimBucket  *b = &buckets[*nb];

		b->out_val = val;
		b->out_isnull = isnull;
		b->has_rows = false;
		b->aggs = palloc0(Max(naggs, 1) * sizeof(DimAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

static void
dim_emit_common(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
				const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
				Datum key, int32 bucket, ScopeTimeGrain grain,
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
			DimBucket	zero = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(DimAggAcc))};

			dim_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &zero, emit, arg);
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
	{
		const int	fc = sp->agg[j].fclause;
		int			ad = -1;

		if (fc & SCOPE_FCLAUSE_ARR_FLAG)
			ad = (fc >> 4) & 0x7;
		else if (ext != NULL && (fc & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0)
			ad = SCOPE_FCLAUSE_DIM_DIM(fc);
		if (ad >= 0 && dim_slot[ad] < 0)
		{
			*inexact = true;
			return;
		}
	}

	rsz = dim_rec_size(&cube->shape, nk);
	if (sp->group_dim < 0)
	{
		DimBucket	single = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(DimAggAcc))};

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
			dim_accumulate(sp, sc, ext, cube->shape, keys, dim_slot, cnt, gm, &single, inexact);
			if (*inexact)
				return;
		}
		if (single.has_rows || (!sp->by_key && !sp->by_month && !sp->grouped_const))
			dim_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &single, emit, arg);
		return;
	}

	{
		const int	gslot = dim_slot[sp->group_dim];
		const bool	gdict = (ext == NULL || ext->out_join_idx < 0) && sc->meta.dim_desc[sp->group_dim].kind == SIFT_SDIM_DICT;
		uint32		ht_cap = 16;
		uint32	   *ht;
		DimBucket  *buckets = palloc(Max(sd->ngroups, 1) * sizeof(DimBucket));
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
			DimBucket  *b;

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
			if (ext != NULL && ext->out_join_idx >= 0)
			{
				Datum		ov = (Datum) 0;
				bool		onull = false;

				if (!ext_pk_lookup(ext, keys[gslot], &ov, &onull))
					continue;
				b = find_bucket_datum(ext, buckets, &nb, ht, ht_cap - 1, ov, onull, sp->naggs);
			}
			else
				b = find_bucket_i64(buckets, &nb, ht, ht_cap - 1, keys[gslot], sp->naggs);
			dim_accumulate(sp, sc, ext, cube->shape, keys, dim_slot, cnt, gm, b, inexact);
			if (*inexact)
				return;
		}
		for (uint32 i = 0; i < nb; i++)
			if (buckets[i].has_rows)
				dim_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &buckets[i], emit, arg);
	}
}

void
sift_f2_scope_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
					   const SiftScopeCubeAcc *cube, Datum key, int32 month,
					   SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	dim_emit_common(sp, sc, dx, NULL, cube, key, month, SCOPE_GRAIN_MONTH, emit, arg, inexact);
}

void
sift_f2_scope_dim_ext_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
						   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						   Datum key, int32 bucket, ScopeTimeGrain grain,
						   SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	dim_emit_common(sp, sc, dx, ext, cube, key, bucket, grain, emit, arg, inexact);
}
