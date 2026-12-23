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
#include "col/f2/cube/leaf_f8.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"

#include "col/f2/agg/scope/acc.h"

typedef struct ExtBucket
{
	int64		gkey;
	Datum	   *out_vals;
	bool	   *out_nulls;
	bool		has_rows;
	ScopeAggAcc  *aggs;
} ExtBucket;

static inline Datum
scope_f8_datum(Oid restype, double v) { return restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v); }

Datum
sift_scope_acc_datum(const SiftAggCall *a, const ScopeAggAcc *acc, bool stored_float, bool has_rows, bool *isnull)
{
	*isnull = false;
	if (!has_rows && a->kind == SAGG_SUM && a->fclause >= 1 && a->fclause <= 63)
		return (*isnull = true), (Datum) 0;
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT || a->kind == SAGG_COUNT_DISTINCT ||
		(a->fclause >= 1 && a->fclause <= 63))
		return Int64GetDatum((int64) acc->cnt);
	if (acc->cnt == 0)
		return (*isnull = true), (Datum) 0;
	if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
	{
		const int64 bits = a->kind == SAGG_MIN ? acc->min_bits : acc->max_bits;

		if (stored_float)
		{
			const double v = scope_bits_double(bits);

			return a->restype == NUMERICOID ? DirectFunctionCall1(float8_numeric, Float8GetDatum(v)) : scope_f8_datum(a->restype, v);
		}
		if (sift_agg_class(a->restype) == SAGG_C_F64)
			return scope_f8_datum(a->restype, (double) bits / (a->arg.scale > 0 ? pow(10.0, a->arg.scale) : 1.0));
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

			return a->kind == SAGG_SUM ? sum_num :
				DirectFunctionCall2(numeric_div, sum_num, NumericGetDatum(int64_to_numeric((int64) acc->cnt)));
		}
		return scope_f8_datum(a->restype, a->kind == SAGG_AVG ? acc->sum_f / (double) acc->cnt : acc->sum_f);
	}
	if (sift_agg_class(a->restype) == SAGG_C_F64)
	{
		double		v = (double) acc->sum / (a->arg.scale > 0 ? pow(10.0, a->arg.scale) : 1.0);

		return scope_f8_datum(a->restype, a->kind == SAGG_AVG ? v / (double) acc->cnt : v);
	}
	{
		SiftI128	v128 = {.lo = (uint64) acc->sum,.hi = (int64) (acc->sum >> 64)};

		if (a->kind == SAGG_SUM)
		{
			if (a->restype == INT8OID && (acc->sum > PG_INT64_MAX || acc->sum < PG_INT64_MIN))
				ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
			return a->restype == INT8OID ? Int64GetDatum((int64) acc->sum) : sift_agg_scaled_numeric(v128, a->arg.scale);
		}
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
eval_derived_dim(const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				 int slot, const int64 *keys, const int *dim_slot, bool *isnull, bool *inexact)
{
	const SiftScopeDerivedDim *dd = &ext->derived[slot];
	TupleTableSlot *tslot = dd->slot;
	ExprContext *ec = dd->ectx;
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext old = MemoryContextSwitchTo(ec->ecxt_per_tuple_memory);
	Datum		res;

	ExecClearTuple(tslot);
	for (int i = 0; i < dd->ninputs; i++)
	{
		const int	d = dd->inputs[i].dim;
		const int64 dv = keys[dim_slot[d]];
		bool		in_null = false;

		if (sc->meta.dim_desc[d].kind == SIFT_SDIM_DICT && dv == SIFT_SCOPE_DIM_DICT_UNSEEN)
		{
			MemoryContextSwitchTo(old);
			*inexact = true;
			return (Datum) 0;
		}
		tslot->tts_values[d] = dim_input_datum(sc, d, dd->inputs[i].in_type, dv, &in_null);
		tslot->tts_isnull[d] = in_null;
	}
	ExecStoreVirtualTuple(tslot);
	MemoryContextSwitchTo(old);
	res = ExecEvalExprSwitchContext(dd->state, ec, isnull);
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

		if (jk == -2)
		{
			rvals[s] = eval_derived_dim(sc, ext, s, keys, dim_slot, &rnulls[s], inexact);
			if (*inexact)
				return false;
		}
		else if (jk < 0)
		{
			if (sc->meta.dim_desc[sp->dim_groups[s].dim].kind == SIFT_SDIM_DICT && dv == SIFT_SCOPE_DIM_DICT_UNSEEN)
			{
				*inexact = true;
				return false;
			}
			rvals[s] = sift_f2_scope_ext_dim_group_datum(sp, sc, s, dv, &rnulls[s]);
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
			const bool	sf = a->kind != SAGG_COUNT_STAR && sift_mm_test(shape.float_meas, (uint32) a->arg.attno);

			v[i] = sift_scope_acc_datum(a, &b->aggs[c], sf, b->has_rows, &n[i]);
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
		sift_mm_test(cube->shape.bin_meas, (uint32) attno) && (cube->leaf[attno].zflags & SIFT_SLA_BINS) != 0;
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
					const bool	flt = sift_mm_test(shape.float_meas, (uint32) a->arg.attno);

					if (first)
					{
						b->aggs[j].min_bits = e->min;
						b->aggs[j].max_bits = e->max;
					}
					else if (flt)
					{
						if (sift_f8_cmp(scope_bits_double(e->min), scope_bits_double(b->aggs[j].min_bits)) < 0)
							b->aggs[j].min_bits = e->min;
						if (sift_f8_cmp(scope_bits_double(e->max), scope_bits_double(b->aggs[j].max_bits)) > 0)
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
			if (sift_mm_test(shape.float_meas, (uint32) a->arg.attno))
			{
				if (!sift_scube_f8_add(&b->aggs[j].sum_f, m->sum_f))
					return (void) (*inexact = true);
			}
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
	buckets[*nb] = (ExtBucket) {.gkey = gkey,.aggs = palloc0(Max(naggs, 1) * sizeof(ScopeAggAcc))};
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
			b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc));
			ht[h] = ++(*nb);
			return b;
		}
	}
}

bool
sift_f2_scope_select_dim(const SiftScopeCubeAcc *cube, int use_rollup, uint32 dim_mask,
						 const SiftScopeDim **sd_out, uint32 *nk_out,
						 uint8 *rdims_out, int dim_slot[SIFT_SCOPE_DIMS_CAP])
{
	const SiftScopeDim *sd = NULL;
	uint8		rdims[SIFT_SCOPE_RDIMS_CAP];
	uint32		nk = 0;

	for (int d = 0; d < SIFT_SCOPE_DIMS_CAP; d++)
		dim_slot[d] = -1;
	if (use_rollup >= 0)
	{
		if ((uint32) use_rollup >= cube->shape.nrollups)
			return false;
		sd = &cube->rollup[use_rollup];
		nk = sd->nk;
		for (uint32 i = 0; i < nk; i++)
			rdims[i] = cube->shape.rollup[use_rollup].dim[i];
	}
	else if (pg_popcount32(dim_mask) == 1)
	{
		const int	d = pg_rightmost_one_pos32(dim_mask);

		if ((uint32) d >= cube->shape.ndims)
			return false;
		sd = &cube->dim[d];
		nk = 1;
		rdims[0] = (uint8) d;
	}
	else
	{
		int			best = -1;
		uint8		best_nk = UINT8_MAX;

		for (uint8 r = 0; r < cube->shape.nrollups; r++)
		{
			uint32		rm = 0;

			for (uint8 i = 0; i < cube->shape.rollup[r].nd; i++)
				rm |= UINT32_C(1) << cube->shape.rollup[r].dim[i];
			if ((dim_mask & ~rm) == 0 && cube->shape.rollup[r].nd < best_nk && !cube->rollup[r].overflow)
			{
				best = (int) r;
				best_nk = cube->shape.rollup[r].nd;
			}
		}
		if (best < 0 || (uint32) best >= cube->shape.nrollups)
			return false;
		sd = &cube->rollup[best];
		nk = sd->nk;
		for (uint32 i = 0; i < nk; i++)
			rdims[i] = cube->shape.rollup[best].dim[i];
	}
	if (sd->overflow)
		return false;
	for (uint32 i = 0; i < nk; i++)
	{
		dim_slot[rdims[i]] = (int) i;
		if (rdims_out != NULL)
			rdims_out[i] = rdims[i];
	}
	*sd_out = sd;
	*nk_out = nk;
	return true;
}

static void
dim_emit_common(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
				const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
				Datum key, int32 bucket, ScopeTimeGrain grain,
				SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const SiftScopeDim *sd;
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	uint32		nk;
	Size		rsz;
	bool		has_dist = false;

	if (sp->map_each)
	{
		sift_f2_scope_map_dim_emit(sp, sc, dx, ext, cube, key, bucket, grain, emit, arg, inexact);
		return;
	}
	if (cube->row_count == 0)
	{
		if (!sp->by_key && !sp->by_month && sp->ngroup_dims == 0 && !sp->grouped_const && sp->nkey_rel_groups == 0)
		{
			ExtBucket	zero = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc))};

			ext_emit_bucket(sp, sc, ext, cube->shape, key, bucket, grain, &zero, emit, arg);
		}
		return;
	}
	if (!sift_f2_scope_dim_setup(sp, ext, cube, &sd, &nk, dim_slot, &has_dist))
	{
		*inexact = true;
		return;
	}

	rsz = sift_rec_size(&cube->shape, nk);
	if (sp->ngroup_dims == 0)
	{
		ExtBucket	single = {.aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc))};

		for (uint32 i = 0; i < sd->ngroups; i++)
		{
			const SiftScopeRecView rv = sift_rec_view(&cube->shape, sd->groups + (Size) i * rsz, nk);

			CHECK_FOR_INTERRUPTS();
			if (rv.cnt == 0)
				continue;
			if (!sift_f2_scope_ext_cell_matches(sp, sc, dx, rv.keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			ext_accumulate(sp, sc, dx, ext, cube->shape, rv.keys, dim_slot, rv.cnt, rv.gm, rv.ge, rv.gb, &single, inexact);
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
			const SiftScopeRecView rv = sift_rec_view(&cube->shape, sd->groups + (Size) i * rsz, nk);


			ExtBucket  *b;

			CHECK_FOR_INTERRUPTS();
			if (rv.cnt == 0)
				continue;
			for (int s = 0; s < sp->ngroup_dims; s++)
				if (sp->dim_groups[s].join < 0 &&
					sc->meta.dim_desc[sp->dim_groups[s].dim].kind == SIFT_SDIM_DICT &&
					rv.keys[dim_slot[sp->dim_groups[s].dim]] == SIFT_SCOPE_DIM_DICT_UNSEEN)
				{
					*inexact = true;
					return;
				}
			if (!sift_f2_scope_ext_cell_matches(sp, sc, dx, rv.keys, dim_slot, inexact))
			{
				if (*inexact)
					return;
				continue;
			}
			if (ext == NULL)
				b = find_bucket_i64(buckets, &nb, ht, ht_cap - 1, rv.keys[dim_slot[sp->dim_groups[0].dim]], sp->naggs);
			else
			{
				if (!sift_f2_scope_resolve_dim_out(sp, sc, ext, rv.keys, dim_slot, rvals, rnulls, inexact))
				{
					if (*inexact)
						return;
					continue;
				}
				b = ext_find_bucket(sp, ext, buckets, &nb, ht, ht_cap - 1, rvals, rnulls);
			}
			ext_accumulate(sp, sc, dx, ext, cube->shape, rv.keys, dim_slot, rv.cnt, rv.gm, rv.ge, rv.gb, b, inexact);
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

bool
sift_f2_scope_read_months(SiftF2Scope *sc, const ScopeSpec *sp, ScopeTimeGrain grain, bool merging,
						  const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q,
						  const SiftScopeMonthWindow *w, SiftScopeAddRowFn add_row, void *add_arg,
						  uint64 *keys_read, bool *inexact, const char **fallback)
{
	int32	   *months = NULL;
	uint32		nm;
	uint64		in_months = 0;
	SiftScopeCubeAcc all;
	bool		exact;

	if (w->empty)
		return true;
	(*keys_read)++;
	if (grain != SCOPE_GRAIN_MONTH)
	{
		typedef bool (*ReadGrainFn)(SiftF2Scope *, const ScopeSpec *, const SiftScopeL2Root *, int64, SiftScopeQueryNeeds, const SiftScopeMonthWindow *, SiftScopeEmitBucket, void *, bool *);
		extern bool sift_f2_scope_read_weeks(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, SiftScopeEmitBucket emit, void *arg, bool *inexact);
		const ReadGrainFn fn = grain == SCOPE_GRAIN_YEAR ? sift_f2_scope_read_years : grain == SCOPE_GRAIN_QUARTER ? sift_f2_scope_read_quarters : grain == SCOPE_GRAIN_WEEK ? sift_f2_scope_read_weeks : sift_f2_scope_read_days;

		if (grain == SCOPE_GRAIN_DAY && merging && sp->month_shifted && sp->shift_months != 0)
			return false;
		return fn(sc, sp, root, key, q, w, add_row, add_arg, inexact);
	}
	nm = sift_f2_scope_key_months(sc, root, key, &q, w, &months, inexact);
	if (*inexact)
		return false;
	for (uint32 i = 0; i < nm; i++)
	{
		SiftScopeCubeAcc c;

		CHECK_FOR_INTERRUPTS();
		if (w->ranged && (months[i] < w->first || months[i] > w->last))
			continue;
		if (sp->time_type == DATEOID && sp->month_utc && !sift_f2_scope_date_utc_bucket_safe(SCOPE_GRAIN_MONTH, months[i]))
		{
			pfree(months);
			*fallback = "the months of the summary are those of UTC, not of the session time zone";
			*inexact = true;
			return false;
		}
		if (!sift_f2_scope_window_month_cube(sc, key, q, w, months[i], &c, inexact))
			continue;
		in_months += c.row_count;
		add_row(add_arg, &c, key, months[i]);
		sift_scube_free(&c);
	}
	if (months != NULL)
		pfree(months);
	if (w->ranged)
		return true;
	q.month = SIFT_SCOPE_NO_MONTH;
	if (!sift_f2_scope_key_cube(sc, key, &q, &all, &exact))
	{
		*inexact |= !exact;
		return in_months == 0;
	}
	*inexact |= !exact;
	in_months = all.row_count == in_months;
	sift_scube_free(&all);
	return in_months;
}

bool
sift_f2_scope_read_merged(SiftF2Scope *sc, const ScopeSpec *sp, const int64 *keys, uint32 nkeys,
						  const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w,
						  SiftScopeAddRowFn add_row, void *add_arg, uint64 *keys_read,
						  int64 *merged_keys, bool *inexact)
{
	SiftScopeCubeAcc all;
	bool		any = false;
	int64	   *ak = NULL;
	uint32		na = keys == NULL ? sift_f2_scope_added_keys(sc, &ak) : 0;

	*merged_keys = 0;
	for (uint32 i = 0, j = 0; i < nkeys || j < na;)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = keys == NULL ? (i < nkeys ? sift_scope_root_at(&sc->meta, i, &scratch) : NULL) :
			sift_scope_l2_find(&sc->meta, keys[i], &scratch);
		int64		key;
		const SiftScopeL2Root *root;
		SiftScopeCubeAcc c;

		if (keys != NULL)
		{
			key = keys[i++];
			root = r;
		}
		else if (r != NULL && (j == na || r->scope_key <= ak[j]))
		{
			key = r->scope_key;
			root = r;
			i++;
			if (j < na && ak[j] == key)
				j++;
		}
		else
		{
			key = ak[j++];
			root = NULL;
		}
		(*keys_read)++;
		if (!sift_f2_scope_read_cube(sc, root, key, *q, w, &c, inexact))
			continue;
		*merged_keys += c.row_count > 0;
		if (sift_f2_scope_flat_need(q))
			sift_scube_flatten_leaves(&c);
		if (any)
		{
			sift_scube_merge(&all, &c, NULL);
			sift_scube_free(&c);
		}
		else
			all = c;
		any = true;
	}
	if (ak != NULL)
		pfree(ak);
	if (any)
	{
		add_row(add_arg, &all, 0, 0);
		sift_scube_free(&all);
	}
	else if (sift_f2_scope_is_scalar(sp))
		add_row(add_arg, sift_scube_none(), 0, 0);
	return !*inexact;
}

SiftScopeSpan
sift_f2_scope_union_window_spans(const SiftScopeMonthWindow *wins, int np)
{
	SiftScopeSpan u = {0};

	for (int i = 0; i < np; i++)
		u = sift_scope_span_union(u, sift_f2_scope_window_span(&wins[i]));
	return u;
}

SiftF2Scope *
sift_f2_scope_open_summary(Relation rel, const ScopeSpec *sp, SiftKeyMap *km, Snapshot snap,
						   SiftScopeSpan span, const int64 *keys, uint32 nkeys)
{
	SiftMeasMask measures = SIFT_MM_ZERO;
	bool		want_dim_bins = false;

	if (sp->map_each)
		for (int i = 0; i < Max(sp->nmap_active, 1); i++)
			sift_mm_set(&measures, sp->map_slots[i]);
	else if (sp->nbin_bands > 0 && sp->bin_band_meas >= 0)
		sift_mm_set(&measures, (uint32) sp->bin_band_meas);
	for (int j = 0; j < sp->naggs; j++)
	{
		if (!(j < 32 && ((sp->map_agg_mask >> j) & 1U)) &&
			((sp->agg[j].kind != SAGG_COUNT_STAR && sp->agg[j].kind != SAGG_COUNT_DISTINCT) || sp->agg[j].fclause == SCOPE_FCLAUSE_DIST_NOTNULL))
			sift_mm_set(&measures, (uint32) sp->agg[j].arg.attno);
		if (sp->has_dim_usage && sp->agg[j].fclause >= 1 && sp->agg[j].fclause <= 63)
			want_dim_bins = true;
	}
	return sift_f2_scope_open_plan(rel, sp->summary_oid, sp->summary_gen, sp->ord, snap, sp->excl_col, keys, nkeys, km, measures, sp->dim_mask, sp->map_meas, span, sift_f2_scope_has_agg_kind(sp, true) || sp->by_member || sift_agg_scope_has_member_lookup(sp), sp->map_each, want_dim_bins);
}

void
sift_f2_scope_init_bound_exprs(PlanState *ps, const List *exprs, int n, int *at, ExprState ***out, Oid **types)
{
	if (n <= 0)
		return;
	*out = palloc(n * sizeof(ExprState *));
	*types = palloc(n * sizeof(Oid));
	for (int i = 0; i < n; i++)
	{
		Expr	   *e = list_nth(exprs, (*at)++);

		(*out)[i] = ExecInitExpr(e, ps);
		(*types)[i] = exprType((Node *) e);
	}
}
