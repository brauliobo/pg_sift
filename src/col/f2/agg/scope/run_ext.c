/*
 * col/f2/agg/scope/run_ext.c - scope summary dimension filtering, grouping, multi-column rollups,
 * small-dimension join composition, and extended runtime emission (FILTER WHERE dim, JOIN dims GROUP BY d.name,
 * MIN/MAX cells, and numeric/float8 cross-type cast emission over INT/F8 leaves).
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

typedef struct ExtAggAcc
{
	uint64		cnt;
	SiftCI128	sum;
	double		sum_f;
	int64		min_bits;
	int64		max_bits;
} ExtAggAcc;

typedef struct ExtBucket
{
	int64		gkey;
	Datum	   *out_vals;
	bool	   *out_nulls;
	bool		has_rows;
	ExtAggAcc  *aggs;
} ExtBucket;

static inline double
ext_bits_double(int64 bits)
{
	double		d;

	memcpy(&d, &bits, sizeof(d));
	return d;
}

static Datum
ext_agg_datum(const SiftAggCall *a, const ExtAggAcc *acc, bool stored_float, bool has_rows, bool *isnull)
{
	*isnull = false;
	if (a->fclause >= 1 && a->fclause <= 63)
	{
		if (a->kind == SAGG_SUM && !has_rows)
		{
			*isnull = true;
			return (Datum) 0;
		}
		return Int64GetDatum((int64) acc->cnt);
	}
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT)
		return Int64GetDatum((int64) acc->cnt);
	if (acc->cnt == 0)
	{
		*isnull = true;
		return (Datum) 0;
	}
	if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
	{
		const int64 bits = a->kind == SAGG_MIN ? acc->min_bits : acc->max_bits;

		if (stored_float)
		{
			const double v = ext_bits_double(bits);

			if (a->restype == NUMERICOID)
				return DirectFunctionCall1(float8_numeric, Float8GetDatum(v));
			return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
		}
		if (sift_agg_class(a->restype) == SAGG_C_F64)
		{
			const double div = a->arg.scale > 0 ? pow(10.0, a->arg.scale) : 1.0;
			const double v = (double) bits / div;

			return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
		}
		if (a->arg.typid == NUMERICOID)
			return sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) bits,.hi = bits < 0 ? -1 : 0}, a->arg.scale);
		return a->arg.typid == INT2OID ? Int16GetDatum((int16) bits) :
			a->arg.typid == INT4OID ? Int32GetDatum((int32) bits) : Int64GetDatum(bits);
	}
	if (stored_float)
	{
		if (a->restype == NUMERICOID)
		{
			Datum		sum_num = DirectFunctionCall1(float8_numeric, Float8GetDatum(acc->sum_f));

			if (a->kind == SAGG_SUM)
				return sum_num;
			return DirectFunctionCall2(numeric_div, sum_num, NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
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
		SiftI128	v128 = {.lo = (uint64) acc->sum,.hi = (int64) (acc->sum >> 64)};

		if (a->restype == INT8OID && (acc->sum > PG_INT64_MAX || acc->sum < PG_INT64_MIN))
			ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
		return a->restype == INT8OID ? Int64GetDatum((int64) acc->sum) : sift_agg_scaled_numeric(v128, a->arg.scale);
	}
	{
		SiftI128	v128 = {.lo = (uint64) acc->sum,.hi = (int64) (acc->sum >> 64)};

		return DirectFunctionCall2(numeric_div, sift_agg_scaled_numeric(v128, a->arg.scale),
								   NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
	}
}

static Datum
dim_input_datum(const SiftF2Scope *sc, int dim, Oid typid, int64 gkey, bool *isnull)
{
	const SiftScopeDimKind kind = (SiftScopeDimKind) sc->meta.dim_desc[dim].kind;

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
	switch (typid)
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

Datum
sift_f2_scope_ext_dim_group_datum(const ScopeSpec *sp, const SiftF2Scope *sc, int slot, int64 gkey, bool *isnull)
{
	return dim_input_datum(sc, sp->dim_groups[slot].dim, sp->dim_groups[slot].type, gkey, isnull);
}

static Datum
eval_derived_dim(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				 int slot, int64 gkey, bool *isnull)
{
	TupleTableSlot *tslot = ext->derived[slot].slot;
	ExprContext *ec = ext->derived[slot].ectx;
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	bool		in_null = false;
	Datum		in_val;
	Datum		res;

	ExecClearTuple(tslot);
	in_val = dim_input_datum(sc, sp->dim_groups[slot].dim, ext->derived[slot].in_type, gkey, &in_null);
	tslot->tts_values[0] = in_val;
	tslot->tts_isnull[0] = in_null;
	ExecStoreVirtualTuple(tslot);
	MemoryContextSwitchTo(old);
	res = ExecEvalExprSwitchContext(ext->derived[slot].state, ec, isnull);
	if (!*isnull && !ext->groups[slot].typbyval)
	{
		MemoryContext old2 = MemoryContextSwitchTo(caller);

		res = datumCopy(res, false, ext->groups[slot].typlen);
		MemoryContextSwitchTo(old2);
	}
	ResetExprContext(ec);
	return res;
}

bool
sift_f2_scope_resolve_dim_out(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				const int64 *keys, const int *dim_slot, Datum *rvals, bool *rnulls, bool *inexact)
{
	for (int s = 0; s < sp->ngroup_dims; s++)
	{
		const int	jk = sp->dim_groups[s].join;
		const int64 dv = keys[dim_slot[sp->dim_groups[s].dim]];

		if (jk < 0)
		{
			if (sc->meta.dim_desc[sp->dim_groups[s].dim].kind == SIFT_SDIM_DICT && dv == SIFT_SCOPE_DIM_DICT_UNSEEN)
			{
				*inexact = true;
				return false;
			}
			rvals[s] = jk == -2 ? eval_derived_dim(sp, sc, ext, s, dv, &rnulls[s]) :
				sift_f2_scope_ext_dim_group_datum(sp, sc, s, dv, &rnulls[s]);
		}
		else
		{
			const int	attr_idx = sp->dim_groups[s].attr - 2;

			if (dv == SIFT_SCOPE_DIM_NULL || !sift_f2_scope_ext_pk_lookup(ext, jk, dv, attr_idx, &rvals[s], &rnulls[s]))
			{
				if (!sp->dim_joins[jk].left)
					return false;
				rvals[s] = ext->groups[s].null_val;
				rnulls[s] = ext->groups[s].null_isnull;
			}
		}
	}
	return true;
}

static void
ext_emit_bucket(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				SiftScopeShape shape, Datum key, int32 bucket, ScopeTimeGrain grain,
				const ExtBucket *b, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];
		const int	didx = scope_col_idx(c, SCOPE_COL_DIM);
		const int	kridx = scope_col_idx(c, SCOPE_COL_KEY_REL_GROUP);

		if (c == SCOPE_COL_KEY || c == SCOPE_COL_MEMBER)
			v[i] = key;
		else if (c == SCOPE_COL_MONTH)
			v[i] = sift_f2_scope_bucket_datum(sp, grain, bucket);
		else if (didx >= 0)
		{
			if (ext == NULL)
				v[i] = sift_f2_scope_ext_dim_group_datum(sp, sc, didx, b->gkey, &n[i]);
			else
			{
				n[i] = b->out_nulls[didx];
				v[i] = b->out_vals[didx];
			}
		}
		else if (kridx >= 0 && ext != NULL && ext->cur_kr_vals != NULL)
		{
			n[i] = ext->cur_kr_nulls[kridx];
			v[i] = ext->cur_kr_vals[kridx];
		}
		else if (scope_col_idx(c, SCOPE_COL_PERIOD) >= 0)
			n[i] = false;
		else
		{
			const SiftAggCall *a = &sp->agg[c];
			const bool	sf = a->kind != SAGG_COUNT_STAR && (((shape.float_meas >> a->arg.attno) & 1) != 0);

			v[i] = ext_agg_datum(a, &b->aggs[c], sf, b->has_rows, &n[i]);
		}
	}
	emit(arg, v, n);
}

bool
sift_f2_scope_ext_cell_matches(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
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
				if (v == SIFT_SCOPE_DIM_DICT_UNSEEN && dx->filters[f].str_missing)
				{
					*inexact = true;
					return false;
				}
				match = dx->filters[f].str_missing ? (flt->neg != 0) : ((v == dx->filters[f].str_code) ^ (flt->neg != 0));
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
				match = sift_f2_scope_sorted_has_i64(dx->joins[flt->ival].keys, dx->joins[flt->ival].nkeys, v);
				break;
			case SDFLT_IS_NULL:
				match = (kind == SIFT_SDIM_DICT ? v == SIFT_SCOPE_DIM_DICT_NULL : v == SIFT_SCOPE_DIM_NULL);
				break;
			case SDFLT_IS_NOT_NULL:
				match = (kind == SIFT_SDIM_DICT ? v != SIFT_SCOPE_DIM_DICT_NULL : v != SIFT_SCOPE_DIM_NULL);
				break;
			case SDFLT_IN_SET:
				match = sift_f2_scope_dim_set_match(&dx->filters[f].set, flt->neg != 0, kind, v, inexact);
				break;
		}
		if (!match)
			return false;
	}
	return true;
}

bool
sift_f2_scope_ext_filter_matches(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
								 const SiftScopeDimExt *ext, int j, int fc,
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
		{
			if (v == SIFT_SCOPE_DIM_NULL)
				return false;
			return (v == ext->fclause_code[j]) != neg;
		}
		if (tag == SCOPE_FCLAUSE_DIM_NULL)
		{
			const bool	is_null = (kind == SIFT_SDIM_DICT ? v == SIFT_SCOPE_DIM_DICT_NULL : v == SIFT_SCOPE_DIM_NULL);

			return neg ? !is_null : is_null;
		}
		if (tag == SCOPE_FCLAUSE_DIM_KEY_EX)
			return v != SIFT_SCOPE_DIM_NULL && (v != 0) != neg;
		if (tag == SCOPE_FCLAUSE_DIM_JOIN_FLT)
		{
			const List *ref = list_nth(sp->join_filter_refs, SCOPE_FCLAUSE_DIM_IDX(fc));
			const int	jk = linitial_int(ref);
			const int	slot = lsecond_int(ref);
			if (v == SIFT_SCOPE_DIM_NULL ||
				!sift_f2_scope_sorted_has_i64(dx->joins[jk].keys, dx->joins[jk].nkeys, v))
				return sp->dim_joins[jk].left && ext->joins[jk].filter_nulls != NULL && ext->joins[jk].filter_nulls[slot];
			return sift_f2_scope_sorted_has_i64(ext->joins[jk].filter_keys[slot], ext->joins[jk].filter_nkeys[slot], v);
		}
	}
	return true;
}

bool
sift_f2_scope_ext_bin_ok(const SiftScopeCubeAcc *cube, int attno)
{
	return cube->shape.dim_bins && attno >= 0 && (uint32) attno < cube->shape.nmeas &&
		((cube->shape.bin_meas >> attno) & 1) != 0 && (cube->leaf[attno].zflags & SIFT_SLA_BINS) != 0;
}

uint64
sift_f2_scope_ext_bin_cnt(SiftScopeShape shape, const SiftScopeGroupBins *bins, const SiftScopeGroupM *gm,
						  int attno, uint64 cnt, int fclause, bool allow_null)
{
	const uint32 mask = (uint32) (fclause - 1);
	uint64		bcnt = (allow_null && (mask & 32)) ? (cnt - gm[attno].nn) : 0;

	if (gm[attno].nn > 0 && bins != NULL)
	{
		const SiftScopeGroupBins *gb = &bins[sift_shape_bin_ord(&shape, attno)];

		for (int bi = 0; bi < 5; bi++)
			if ((mask >> bi) & 1)
				bcnt += gb->bin_n[bi];
	}
	return bcnt;
}

static void
ext_accumulate(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
			   const SiftScopeDimExt *ext, SiftScopeShape shape,
			   const int64 *keys, const int *dim_slot, uint64 cnt, const SiftScopeGroupM *gm,
			   const SiftScopeGroupExt *ge, const SiftScopeGroupBins *gb, ExtBucket *b, bool *inexact)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->fclause != 0 && !sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, a->fclause, keys, dim_slot, inexact))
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

			if (a->fclause >= 1 && a->fclause <= 63)
			{
				b->aggs[j].cnt += sift_f2_scope_ext_bin_cnt(shape, gb, gm, a->arg.attno, cnt, a->fclause, true);
				continue;
			}
			if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
			{
				if (m->nn > 0 && ge != NULL)
				{
					const SiftScopeGroupExt *e = &ge[a->arg.attno];
					const bool	first = b->aggs[j].cnt == 0;
					const bool	flt = (shape.float_meas >> a->arg.attno) & 1;

					if (first)
					{
						b->aggs[j].min_bits = e->min;
						b->aggs[j].max_bits = e->max;
					}
					else if (flt)
					{
						if (sift_f8_cmp(ext_bits_double(e->min), ext_bits_double(b->aggs[j].min_bits)) < 0)
							b->aggs[j].min_bits = e->min;
						if (sift_f8_cmp(ext_bits_double(e->max), ext_bits_double(b->aggs[j].max_bits)) > 0)
							b->aggs[j].max_bits = e->max;
					}
					else
					{
						if (e->min < b->aggs[j].min_bits)
							b->aggs[j].min_bits = e->min;
						if (e->max > b->aggs[j].max_bits)
							b->aggs[j].max_bits = e->max;
					}
					b->aggs[j].cnt += m->nn;
				}
				continue;
			}
			b->aggs[j].cnt += m->nn;
			if ((shape.float_meas >> a->arg.attno) & 1)
				b->aggs[j].sum_f += m->sum_f;
			else
				b->aggs[j].sum += m->sum;
		}
	}
}

bool
sift_f2_scope_ext_pk_lookup(const SiftScopeDimExt *ext, int join_idx, int64 pk, int attr_idx, Datum *val_out, bool *null_out)
{
	const int	nout = ext->joins[join_idx].n_out;
	uint32		h = (uint32) sift_fmix64((uint64) pk) & ext->joins[join_idx].pk_mask;

	if (ext->joins[join_idx].pk_used == NULL)
		return false;
	while (ext->joins[join_idx].pk_used[h])
	{
		if (ext->joins[join_idx].pk_keys[h] == pk)
		{
			*val_out = ext->joins[join_idx].pk_vals[h * nout + attr_idx];
			*null_out = ext->joins[join_idx].pk_nulls[h * nout + attr_idx];
			return true;
		}
		h = (h + 1) & ext->joins[join_idx].pk_mask;
	}
	return false;
}

static ExtBucket *
find_bucket_i64(ExtBucket *buckets, uint32 *nb, uint32 *ht, uint32 ht_mask, int64 gkey, int naggs)
{
	uint32		h = (uint32) sift_fmix64((uint64) gkey) & ht_mask;

	while (ht[h] != 0)
	{
		ExtBucket  *b = &buckets[ht[h] - 1];

		if (b->gkey == gkey)
			return b;
		h = (h + 1) & ht_mask;
	}
	buckets[*nb] = (ExtBucket) {.gkey = gkey,.aggs = palloc0(Max(naggs, 1) * sizeof(ExtAggAcc))};
	ht[h] = ++(*nb);
	return &buckets[*nb - 1];
}

static ExtBucket *
ext_find_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, ExtBucket *buckets, uint32 *nb,
				uint32 *ht, uint32 ht_mask, const Datum *vals, const bool *nulls)
{
	uint32		hash = 0;

	for (int i = 0; i < sp->ngroup_key_dims; i++)
	{
		const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;
		const uint32 h = nulls[i] ? UINT32_C(0x9e3779b9) :
			DatumGetUInt32(FunctionCall1Coll(ext->groups[i].hash, coll, vals[i]));

		hash ^= sift_fmix64((uint64) h + (uint64) i * UINT64_C(0x9e3779b97f4a7c15));
	}
	{
		uint32		h = hash & ht_mask;

		while (ht[h] != 0)
		{
			ExtBucket  *b = &buckets[ht[h] - 1];
			bool		same = true;

			for (int i = 0; i < sp->ngroup_key_dims; i++)
			{
				const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;

				if (b->out_nulls[i] != nulls[i] ||
					(!nulls[i] && !DatumGetBool(FunctionCall2Coll(ext->groups[i].eq, coll, b->out_vals[i], vals[i]))))
				{
					same = false;
					break;
				}
			}
			if (same)
				return b;
			h = (h + 1) & ht_mask;
		}
		{
			ExtBucket  *b = &buckets[*nb];

			b->out_vals = palloc_array(Datum, sp->ngroup_dims);
			b->out_nulls = palloc_array(bool, sp->ngroup_dims);
			for (int i = 0; i < sp->ngroup_dims; i++)
			{
				b->out_vals[i] = vals[i];
				b->out_nulls[i] = nulls[i];
			}
			b->has_rows = false;
			b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(ExtAggAcc));
			ht[h] = ++(*nb);
			return b;
		}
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
	bool		needs_mm = false;

	if (sp->map_each)
	{
		sift_f2_scope_map_dim_emit(sp, sc, dx, ext, cube, key, bucket, grain, emit, arg, inexact);
		return;
	}
	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX)
			needs_mm = true;
	if (cube->row_count == 0)
	{
		if (!sp->by_key && !sp->by_month && sp->ngroup_dims == 0 && !sp->grouped_const && sp->nkey_rel_groups == 0)
		{
			ExtBucket	zero = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(ExtAggAcc))};

			ext_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &zero, emit, arg);
		}
		return;
	}
	for (int j = 0; j < sp->naggs; j++)
	{
		if (sp->agg[j].kind != SAGG_COUNT_STAR && (cube->leaf[sp->agg[j].arg.attno].zflags & SIFT_SLA_SKIP))
		{
			*inexact = true;
			return;
		}
		if (sp->agg[j].fclause >= 1 && sp->agg[j].fclause <= 63 &&
			!sift_f2_scope_ext_bin_ok(cube, sp->agg[j].arg.attno))
		{
			*inexact = true;
			return;
		}
	}
	if (needs_mm && !cube->shape.minmax)
	{
		*inexact = true;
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
	for (int i = 0; i < sp->ngroup_dims; i++)
		if (dim_slot[sp->dim_groups[i].dim] < 0)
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

	rsz = sift_rec_size(&cube->shape, nk);
	if (sp->ngroup_dims == 0)
	{
		ExtBucket	single = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(ExtAggAcc))};

		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const char *rec = sd->groups + (Size) i * rsz;
			const int64 *keys = (const int64 *) rec;
			const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));
			const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));
			const SiftScopeGroupExt *ge = cube->shape.minmax ?
				(const SiftScopeGroupExt *) ((const char *) gm + (Size) cube->shape.nmeas * sizeof(SiftScopeGroupM)) : NULL;
			const SiftScopeGroupBins *gb = cube->shape.dim_bins ? sift_rec_bins(&cube->shape, (char *) rec, nk) : NULL;

			CHECK_FOR_INTERRUPTS();
			if (cnt == 0)
				continue;
			if (!sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			ext_accumulate(sp, sc, dx, ext, cube->shape, keys, dim_slot, cnt, gm, ge, gb, &single, inexact);
			if (*inexact)
				return;
		}
		if (single.has_rows || (!sp->by_key && !sp->by_month && !sp->grouped_const && sp->nkey_rel_groups == 0))
			ext_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &single, emit, arg);
		return;
	}

	{
		uint32		ht_cap = 16;
		uint32	   *ht;
		ExtBucket  *buckets = palloc(Max(sd->ngroups, 1) * sizeof(ExtBucket));
		uint32		nb = 0;
		Datum	   *rvals = ext != NULL ? palloc_array(Datum, sp->ngroup_dims) : NULL;
		bool	   *rnulls = ext != NULL ? palloc_array(bool, sp->ngroup_dims) : NULL;

		while (ht_cap < sd->ngroups * 2)
			ht_cap *= 2;
		ht = palloc0(ht_cap * sizeof(uint32));
		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const char *rec = sd->groups + (Size) i * rsz;
			const int64 *keys = (const int64 *) rec;
			const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));
			const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));
			const SiftScopeGroupExt *ge = cube->shape.minmax ?
				(const SiftScopeGroupExt *) ((const char *) gm + (Size) cube->shape.nmeas * sizeof(SiftScopeGroupM)) : NULL;
			const SiftScopeGroupBins *gb = cube->shape.dim_bins ? sift_rec_bins(&cube->shape, (char *) rec, nk) : NULL;


			ExtBucket  *b;

			CHECK_FOR_INTERRUPTS();
			if (cnt == 0)
				continue;
			for (int s = 0; s < sp->ngroup_dims; s++)
				if (sp->dim_groups[s].join < 0 &&
					sc->meta.dim_desc[sp->dim_groups[s].dim].kind == SIFT_SDIM_DICT &&
					keys[dim_slot[sp->dim_groups[s].dim]] == SIFT_SCOPE_DIM_DICT_UNSEEN)
				{
					*inexact = true;
					return;
				}
			if (!sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			if (ext == NULL)
				b = find_bucket_i64(buckets, &nb, ht, ht_cap - 1, keys[dim_slot[sp->dim_groups[0].dim]], sp->naggs);
			else
			{
				if (!sift_f2_scope_resolve_dim_out(sp, sc, ext, keys, dim_slot, rvals, rnulls, inexact))
				{
					if (*inexact)
						return;
					continue;
				}
				b = ext_find_bucket(sp, ext, buckets, &nb, ht, ht_cap - 1, rvals, rnulls);
			}
			ext_accumulate(sp, sc, dx, ext, cube->shape, keys, dim_slot, cnt, gm, ge, gb, b, inexact);
			if (*inexact)
				return;
		}
		for (uint32 i = 0; i < nb; i++)
			if (buckets[i].has_rows)
				ext_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &buckets[i], emit, arg);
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
