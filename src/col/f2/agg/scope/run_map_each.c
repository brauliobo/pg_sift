/*
 * col/f2/agg/scope/run_map_each.c - O(1) executor for CROSS JOIN LATERAL jsonb_each(map)
 * queries over complete SiftScopeMapMeasures slots, with optional dim rollups and
 * SEC_SCOPE_ENTITY_MONTH per-slot distinct entity counts.
 */
/* check-memory: allow-allocs bounded to <= 32 map slots and cube rollup groups */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_collation_d.h"
#include "catalog/pg_type.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/typcache.h"

#include "agg/agg.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"

#define SIFT_MAP_DIST_MEMBERS	DIST_FALLBACK_MAX_MEMBERS

typedef struct MapAggAcc
{
	uint64		cnt;
	SiftCI128	sum;
	double		sum_f;
	int64		min_bits;
	int64		max_bits;
	int32		last_eid;
} MapAggAcc;

typedef struct MapDimBucket
{
	int			grp_idx;
	Datum		out_vals[SCOPE_DIM_GROUPS_MAX];
	bool		out_nulls[SCOPE_DIM_GROUPS_MAX];
	bool		has_rows;
	MapAggAcc  *aggs;
} MapDimBucket;

static inline double
map_bits_double(int64 bits)
{
	double		d;

	memcpy(&d, &bits, sizeof(d));
	return d;
}

static inline Size
map_rec_size(const SiftScopeShape *s, uint32 nk)
{
	return (Size) (nk + 1) * sizeof(int64) +
		(Size) s->nmeas * (sizeof(SiftScopeGroupM) + (s->minmax ? sizeof(SiftScopeGroupExt) : 0));
}

static bool
whole_month_win(const SiftScopeMonthWindow *w)
{
	if (w == NULL || !w->ranged)
		return true;
	if (w->has_lo && w->lo != sift_scope_month_first(w->first))
		return false;
	if (!w->hi_max && !sift_scope_ends_by(sift_scope_month_end(w->last), w->hi))
		return false;
	return true;
}

static bool
const_lists_equal(const List *a, const List *b)
{
	ListCell   *x;
	ListCell   *y;

	forboth(x, a, y, b)
	{
		const Const *ca = lfirst_node(Const, x);
		const Const *cb = lfirst_node(Const, y);

		if (ca->constisnull != cb->constisnull)
			return false;
		if (!ca->constisnull)
		{
			TypeCacheEntry *tc = lookup_type_cache(ca->consttype, TYPECACHE_EQ_OPR_FINFO);
			Oid			coll = OidIsValid(ca->constcollid) ? ca->constcollid : DEFAULT_COLLATION_OID;

			if (OidIsValid(tc->eq_opr_finfo.fn_oid))
			{
				if (!DatumGetBool(FunctionCall2Coll(&tc->eq_opr_finfo, coll, ca->constvalue, cb->constvalue)))
					return false;
			}
			else if (!datum_image_eq(ca->constvalue, cb->constvalue, ca->constbyval, ca->constlen))
				return false;
		}
	}
	return true;
}

static int
build_slot_groups(const ScopeSpec *sp, int *slot_grp, int *grp_rep)
{
	int			ng = 0;

	for (int i = 0; i < sp->nmap_active; i++)
	{
		const List *vi = sp->nmap_groups > 0 ? list_nth(sp->map_slot_vals, i) : NIL;
		int			found = -1;

		for (int g = 0; g < ng; g++)
		{
			if (sp->nmap_groups == 0 || const_lists_equal(vi, list_nth(sp->map_slot_vals, grp_rep[g])))
			{
				found = g;
				break;
			}
		}
		if (found < 0)
		{
			found = ng;
			grp_rep[ng++] = i;
		}
		slot_grp[i] = found;
	}
	return ng;
}

static Datum
map_dim_agg_datum(const SiftAggCall *a, const MapAggAcc *acc, bool stored_float, bool *isnull)
{
	*isnull = false;
	if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT || a->kind == SAGG_COUNT_DISTINCT)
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
			const double v = map_bits_double(bits);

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

static void
fill_map_key_col(const ScopeSpec *sp, int slot_rep, int midx, Datum *v, bool *n)
{
	const Const *c = list_nth_node(Const, list_nth(sp->map_slot_vals, slot_rep), midx);

	*n = c->constisnull;
	*v = c->constvalue;
}

static void
emit_zero_map_row(const ScopeSpec *sp, Datum key, SiftScopeEmitRow emit, void *arg)
{
	Datum	   *v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	c = sp->col[i];

		if (c >= 0)
		{
			const SiftAggCall *a = &sp->agg[c];

			if (a->kind == SAGG_COUNT_STAR || a->kind == SAGG_COUNT || a->kind == SAGG_COUNT_DISTINCT)
				v[i] = Int64GetDatum(0);
			else
				n[i] = true;
		}
		else if (c == SCOPE_COL_KEY)
			v[i] = key;
		else if (c == SCOPE_COL_KEYS)
			v[i] = Int64GetDatum(0);
		else
			n[i] = true;
	}
	emit(arg, v, n);
}

static bool
merge_slot_leaf(SiftScopeLeafAgg *dst, uint64 *total_nn, const SiftScopeCubeAcc *c, int attno, bool first)
{
	const SiftScopeLeafAgg *src = &c->leaf[attno];
	const uint64 nn = c->row_count > src->nnull ? c->row_count - src->nnull : 0;

	if (nn == 0)
		return false;
	if (first)
	{
		*dst = *src;
		dst->nnull = 0;
		*total_nn = nn;
		return true;
	}
	*total_nn += nn;
	if (dst->zflags & SIFT_SLA_FLOAT)
	{
		dst->sum_f += src->sum_f;
		if (sift_f8_cmp(map_bits_double(src->min), map_bits_double(dst->min)) < 0)
			dst->min = src->min;
		if (sift_f8_cmp(map_bits_double(src->max), map_bits_double(dst->max)) > 0)
			dst->max = src->max;
	}
	else
	{
		dst->sum += src->sum;
		if (src->min < dst->min)
			dst->min = src->min;
		if (src->max > dst->max)
			dst->max = src->max;
	}
	if ((dst->zflags & SIFT_SLA_BINS) && (src->zflags & SIFT_SLA_BINS))
		for (int b = 0; b < 5; b++)
			dst->bin_n[b] += src->bin_n[b];
	else
		dst->zflags &= ~SIFT_SLA_BINS;
	return true;
}

void
sift_f2_scope_map_each_emit(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
							ScopeTimeGrain grain, int d1m, Datum key, int32 month,
							const SiftScopeCubeAcc *c, const Datum *kr_vals, const bool *kr_nulls,
							int64 merged_keys, Datum member_key_datum,
							SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const bool	grouped = sp->by_key || sp->by_month || sp->grouped_const || sp->ngroup_dims > 0 || sp->nkey_rel_groups > 0 || sp->nmap_groups > 0;
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS];
	int			ngroups;
	bool		emitted = false;

	if (sp->nmap_active == 0 || c->row_count == 0)
	{
		if (!grouped)
			emit_zero_map_row(sp, key, emit, arg);
		return;
	}
	for (int s = 0; s < sp->nmap_active; s++)
	{
		const int	attno = sp->map_slots[s];

		if ((uint32) attno >= c->shape.nmeas || (c->leaf[attno].zflags & SIFT_SLA_SKIP))
		{
			*inexact = true;
			return;
		}
	}
	ngroups = build_slot_groups(sp, slot_grp, grp_rep);
	for (int g = 0; g < ngroups; g++)
	{
		SiftScopeCubeAcc syn = {0};
		const SiftScopeCubeAcc *use_c = c;
		int			use_attno = sp->map_slots[grp_rep[g]];
		int			nslots_in_g = 0;
		bool		have_rows = false;
		Datum	   *v;
		bool	   *n;

		for (int s = 0; s < sp->nmap_active; s++)
		{
			const int	attno = sp->map_slots[s];

			if (slot_grp[s] != g || c->row_count <= c->leaf[attno].nnull)
				continue;
			nslots_in_g++;
			use_attno = attno;
			if (ngroups != sp->nmap_active)
			{
				uint64		tnn = syn.row_count;

				merge_slot_leaf(&syn.leaf[0], &tnn, c, attno, !have_rows);
				syn.row_count = tnn;
			}
			have_rows = true;
		}
		if (!have_rows)
			continue;
		if (ngroups != sp->nmap_active)
		{
			syn.shape = c->shape;
			syn.shape.nmeas = 1;
			syn.shape.float_meas = (syn.leaf[0].zflags & SIFT_SLA_FLOAT) ? 1U : 0U;
			syn.shape.bin_meas = (syn.leaf[0].zflags & SIFT_SLA_BINS) ? 1U : 0U;
			use_c = &syn;
		}
		v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
		n = palloc0(Max(sp->ncols, 1) * sizeof(bool));
		for (int i = 0; i < sp->ncols; i++)
		{
			const int	ci = sp->col[i];
			const int	mkidx = scope_col_map_key_idx(ci);
			const int	kridx = scope_col_key_rel_idx(ci);

			if (mkidx >= 0)
			{
				fill_map_key_col(sp, grp_rep[g], mkidx, &v[i], &n[i]);
				continue;
			}
			if (kridx >= 0 && kr_vals != NULL)
			{
				n[i] = kr_nulls[kridx];
				v[i] = kr_vals[kridx];
				continue;
			}
			if (ci <= SCOPE_COL_PERIOD && ci > SCOPE_COL_PERIOD - SCOPE_PERIOD_LABELS_MAX)
			{
				n[i] = false;
				continue;
			}
			if (ci >= 0)
			{
				SiftAggCall call = sp->agg[ci];
				uint64		dval = 0;
				bool		is_dist = false;
				const bool	is_map = (sp->map_agg_mask & (UINT32_C(1) << ci)) != 0;

				if (!is_map && call.kind != SAGG_COUNT_STAR &&
					(nslots_in_g > 1 || c->leaf[use_attno].nnull > 0))
				{
					*inexact = true;
					return;
				}
				if (is_map)
				{
					if (call.kind == SAGG_COUNT_STAR)
						call.kind = SAGG_COUNT;
					if (ngroups != sp->nmap_active)
					{
						if (call.kind == SAGG_COUNT_DISTINCT)
						{
							*inexact = true;
							return;
						}
						call.arg.attno = 0;
					}
					else
						call.arg.attno = use_attno;
				}
				if (!sift_f2_scope_col_check(sc, sp, w, grain, month, &call, use_c, d1m, &dval, &is_dist))
				{
					*inexact = true;
					return;
				}
				v[i] = is_dist ? Int64GetDatum((int64) dval) : sift_f2_scope_agg_datum(&call, use_c, &n[i]);
			}
			else if (ci == SCOPE_COL_KEY)
				v[i] = sp->by_member ? member_key_datum : key;
			else if (ci == SCOPE_COL_MONTH)
				v[i] = sift_f2_scope_bucket_datum(sp, grain, month);
			else if (ci == SCOPE_COL_KEYS)
			{
				if (c->leaf[use_attno].nnull > 0 || nslots_in_g > 1)
				{
					*inexact = true;
					return;
				}
				v[i] = Int64GetDatum(merged_keys);
			}
		}
		emit(arg, v, n);
		emitted = true;
	}
	if (!emitted && !grouped)
		emit_zero_map_row(sp, key, emit, arg);
}

static uint32
map_dim_bucket_hash(const ScopeSpec *sp, const SiftScopeDimExt *ext, int grp_idx,
					const Datum *vals, const bool *nulls)
{
	uint32		hash = (uint32) sift_fmix64((uint64) grp_idx);

	for (int i = 0; i < sp->ngroup_key_dims; i++)
	{
		const Oid	coll = OidIsValid(ext->out_colls[i]) ? ext->out_colls[i] : DEFAULT_COLLATION_OID;
		const uint32 h = nulls[i] ? UINT32_C(0x9e3779b9) :
			DatumGetUInt32(FunctionCall1Coll(ext->out_hash[i], coll, vals[i]));

		hash ^= sift_fmix64((uint64) h + (uint64) (i + 1) * UINT64_C(0x9e3779b97f4a7c15));
	}
	return hash;
}

static MapDimBucket *
find_map_dim_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, MapDimBucket *buckets,
					uint32 *nb, uint32 *ht, uint32 ht_mask, int grp_idx,
					const Datum *vals, const bool *nulls, bool create)
{
	const uint32 hash = map_dim_bucket_hash(sp, ext, grp_idx, vals, nulls);
	uint32		h = hash & ht_mask;

	while (ht[h] != 0)
	{
		MapDimBucket *b = &buckets[ht[h] - 1];
		bool		same = b->grp_idx == grp_idx;

		for (int i = 0; same && i < sp->ngroup_key_dims; i++)
		{
			const Oid	coll = OidIsValid(ext->out_colls[i]) ? ext->out_colls[i] : DEFAULT_COLLATION_OID;

			if (b->out_nulls[i] != nulls[i] ||
				(!nulls[i] && !DatumGetBool(FunctionCall2Coll(ext->out_eq[i], coll, b->out_vals[i], vals[i]))))
				same = false;
		}
		if (same)
			return b;
		h = (h + 1) & ht_mask;
	}
	if (!create)
		return NULL;
	{
		MapDimBucket *b = &buckets[*nb];

		b->grp_idx = grp_idx;
		for (int i = 0; i < sp->ngroup_dims; i++)
		{
			b->out_vals[i] = vals[i];
			b->out_nulls[i] = nulls[i];
		}
		b->has_rows = false;
		b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(MapAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

static void
map_dim_accumulate(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
				   const SiftScopeDimExt *ext, SiftScopeShape shape,
				   const int64 *keys, const int *dim_slot, uint64 cnt, const SiftScopeGroupM *gm,
				   const SiftScopeGroupExt *ge, int attno, MapDimBucket *b, bool *inexact)
{
	b->has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = (sp->map_agg_mask & (UINT32_C(1) << j)) != 0;
		const int	use_att = is_map ? attno : a->arg.attno;
		const SiftScopeGroupM *m;

		if (a->kind == SAGG_COUNT_DISTINCT)
			continue;
		if (a->fclause != 0 && !sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, a->fclause, keys, dim_slot, inexact))
		{
			if (*inexact)
				return;
			continue;
		}
		if (a->kind == SAGG_COUNT_STAR)
		{
			b->aggs[j].cnt += is_map ? gm[attno].nn : cnt;
			continue;
		}
		if (!is_map && gm[attno].nn < cnt)
		{
			*inexact = true;
			return;
		}
		m = &gm[use_att];
		if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			if (m->nn > 0 && ge != NULL)
			{
				const SiftScopeGroupExt *e = &ge[use_att];
				const bool	first = b->aggs[j].cnt == 0;
				const bool	flt = ((shape.float_meas >> use_att) & 1) != 0;

				if (first)
				{
					b->aggs[j].min_bits = e->min;
					b->aggs[j].max_bits = e->max;
				}
				else if (flt)
				{
					if (sift_f8_cmp(map_bits_double(e->min), map_bits_double(b->aggs[j].min_bits)) < 0)
						b->aggs[j].min_bits = e->min;
					if (sift_f8_cmp(map_bits_double(e->max), map_bits_double(b->aggs[j].max_bits)) > 0)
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
		if ((shape.float_meas >> use_att) & 1)
			b->aggs[j].sum_f += m->sum_f;
		else
			b->aggs[j].sum += m->sum;
	}
}

static bool
resolve_dim_out(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
				const int64 *keys, const int *dim_slot, Datum *rvals, bool *rnulls, bool *inexact)
{
	for (int s = 0; s < sp->ngroup_dims; s++)
	{
		const int	jk = sp->group_dim_joins[s];
		const int64 dv = keys[dim_slot[sp->group_dims[s]]];

		if (jk < 0)
		{
			if (sc->meta.dim_desc[sp->group_dims[s]].kind == SIFT_SDIM_DICT && dv == SIFT_SCOPE_DIM_DICT_UNSEEN)
			{
				*inexact = true;
				return false;
			}
			rvals[s] = sift_f2_scope_ext_dim_group_datum(sp, sc, s, dv, &rnulls[s]);
		}
		else
		{
			const int	attr_idx = sp->group_dim_attrs[s] - 2;

			if (dv == SIFT_SCOPE_DIM_NULL || !sift_f2_scope_ext_pk_lookup(ext, jk, dv, attr_idx, &rvals[s], &rnulls[s]))
			{
				if (!sp->dim_join_left[jk])
					return false;
				rvals[s] = ext->null_vals[s];
				rnulls[s] = ext->null_nulls[s];
			}
		}
	}
	return true;
}

static bool
map_dim_dist_months(const ScopeSpec *sp, const SiftScopeMonthWindow *w, ScopeTimeGrain grain, int32 bucket,
					int32 *mo_lo, int32 *mo_hi)
{
	if (sp->by_month)
	{
		if (grain == SCOPE_GRAIN_MONTH)
			*mo_lo = *mo_hi = bucket;
		else if (grain == SCOPE_GRAIN_QUARTER)
			*mo_lo = bucket * 3, *mo_hi = *mo_lo + 2;
		else if (grain == SCOPE_GRAIN_YEAR)
			*mo_lo = (bucket - 2000) * 12, *mo_hi = *mo_lo + 11;
		else
			return false;
		if (w != NULL && w->ranged && ((w->has_lo && w->lo > sift_scope_month_first(*mo_lo)) ||
									   (!w->hi_max && !sift_scope_ends_by(sift_scope_month_end(*mo_hi), w->hi))))
			return false;
		return true;
	}
	if (w == NULL || !w->ranged)
	{
		*mo_lo = *mo_hi = SIFT_SCOPE_NO_MONTH;
		return true;
	}
	if (!whole_month_win(w))
		return false;
	*mo_lo = w->has_lo ? w->first : (SIFT_SCOPE_NO_MONTH + 1);
	*mo_hi = w->hi_max ? INT32_MAX : w->last;
	return true;
}

static void
count_dim_distinct(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
				   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube, int32 bucket, ScopeTimeGrain grain,
				   const int *dim_slot, const int *slot_grp, MapDimBucket *buckets, uint32 *nb,
				   uint32 *ht, uint32 ht_mask, bool *inexact)
{
	const SiftF2ScopeParts *p = sc != NULL ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;
	int32		mo_lo,
				mo_hi;
	uint32		nent = 0;
	const uint32 *ids;

	if (sc == NULL || sc->nchanged > 0 || !(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) || sc->meta.entity_month.len == 0 ||
		p == NULL || p->any_dirty || p->added != NULL ||
		cube->shape.ndsets == 0 || cube->dset[0] == NULL || cube->dset[0]->overflow || cube->dset[0]->n > SIFT_MAP_DIST_MEMBERS ||
		!map_dim_dist_months(sp, ext != NULL ? ext->w_cur : NULL, grain, bucket, &mo_lo, &mo_hi))
	{
		*inexact = true;
		return;
	}
	ids = sift_scube_dset_ids(cube, 0, &nent);
	for (uint32 ei = 0; ei < nent; ei++)
	{
		SiftScopeCubeAcc ec;
		const SiftScopeDim *esd;
		uint32		enk;
		Size		ersz;

		CHECK_FOR_INTERRUPTS();
		if (!sift_scope_entity_month_cube(&sc->meta, (int64) ids[ei], mo_lo, mo_hi, true, sp->excl_col == 0, cube->shape, &ec))
			continue;
		if (sp->use_rollup >= 0)
		{
			if ((uint32) sp->use_rollup >= ec.shape.nrollups)
			{
				sift_scube_free(&ec);
				*inexact = true;
				return;
			}
			esd = &ec.rollup[sp->use_rollup];
		}
		else
		{
			const int	d = pg_rightmost_one_pos32(sp->dim_mask);

			if ((uint32) d >= ec.shape.ndims)
			{
				sift_scube_free(&ec);
				*inexact = true;
				return;
			}
			esd = &ec.dim[d];
		}
		if (esd->overflow)
		{
			sift_scube_free(&ec);
			*inexact = true;
			return;
		}
		enk = esd->nk;
		ersz = map_rec_size(&ec.shape, enk);
		for (uint32 i = 0; i < esd->ngroups; i++)
		{
			const char *rec = esd->groups + (Size) i * ersz;
			const int64 *ekeys = (const int64 *) rec;
			const uint64 ecnt = *(const uint64 *) (rec + (Size) enk * sizeof(int64));
			const SiftScopeGroupM *egm = (const SiftScopeGroupM *) (rec + (Size) (enk + 1) * sizeof(int64));
			Datum		rvals[SCOPE_DIM_GROUPS_MAX];
			bool		rnulls[SCOPE_DIM_GROUPS_MAX];

			if (ecnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, ekeys, dim_slot, inexact))
			{
				if (*inexact)
				{
					sift_scube_free(&ec);
					return;
				}
				continue;
			}
			if (!resolve_dim_out(sp, sc, ext, ekeys, dim_slot, rvals, rnulls, inexact))
			{
				if (*inexact)
				{
					sift_scube_free(&ec);
					return;
				}
				continue;
			}
			for (int s = 0; s < sp->nmap_active; s++)
			{
				const int	attno = sp->map_slots[s];
				MapDimBucket *b;

				if ((uint32) attno >= ec.shape.nmeas || (ec.leaf[attno].zflags & SIFT_SLA_SKIP))
				{
					sift_scube_free(&ec);
					*inexact = true;
					return;
				}
				if (egm[attno].nn == 0)
					continue;
				b = find_map_dim_bucket(sp, ext, buckets, nb, ht, ht_mask, slot_grp[s], rvals, rnulls, false);
				if (b == NULL)
					continue;
				for (int j = 0; j < sp->naggs; j++)
				{
					if (sp->agg[j].kind != SAGG_COUNT_DISTINCT)
						continue;
					if (sp->agg[j].fclause != 0 && !(sp->agg[j].fclause & SCOPE_FCLAUSE_DIST_NOTNULL) &&
						!sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, sp->agg[j].fclause, ekeys, dim_slot, inexact))
					{
						if (*inexact)
						{
							sift_scube_free(&ec);
							return;
						}
						continue;
					}
					if (b->aggs[j].last_eid != (int32) (ei + 1))
					{
						b->aggs[j].last_eid = (int32) (ei + 1);
						b->aggs[j].cnt++;
					}
				}
			}
		}
		sift_scube_free(&ec);
	}
}

void
sift_f2_scope_map_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
						   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						   Datum key, int32 bucket, ScopeTimeGrain grain,
						   SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	const bool	grouped = sp->by_key || sp->by_month || sp->grouped_const || sp->ngroup_dims > 0 || sp->nkey_rel_groups > 0 || sp->nmap_groups > 0;
	const SiftScopeDim *sd;
	uint8		rdims[SIFT_SCOPE_RDIMS_CAP];
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS];
	int			ngroups;
	uint32		nk,
				ht_cap = 16,
				nb = 0;
	uint32	   *ht;
	MapDimBucket *buckets;
	Size		rsz,
				max_buckets;
	bool		needs_mm = false,
				has_dist = false;

	if (sp->nmap_active == 0 || cube->row_count == 0)
	{
		if (!grouped)
			emit_zero_map_row(sp, key, emit, arg);
		return;
	}
	for (int s = 0; s < sp->nmap_active; s++)
	{
		const int	attno = sp->map_slots[s];

		if ((uint32) attno >= cube->shape.nmeas || (cube->leaf[attno].zflags & SIFT_SLA_SKIP))
		{
			*inexact = true;
			return;
		}
	}
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];

		if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
			needs_mm = true;
		if (a->kind == SAGG_COUNT_DISTINCT)
			has_dist = true;
		if (!(sp->map_agg_mask & (UINT32_C(1) << j)) && a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT_DISTINCT &&
			((uint32) a->arg.attno >= cube->shape.nmeas || (cube->leaf[a->arg.attno].zflags & SIFT_SLA_SKIP)))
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
		if (dim_slot[sp->group_dims[i]] < 0)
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
	ngroups = build_slot_groups(sp, slot_grp, grp_rep);
	if (has_dist && ngroups != sp->nmap_active)
	{
		*inexact = true;
		return;
	}
	rsz = map_rec_size(&cube->shape, nk);
	max_buckets = (Size) Max(sd->ngroups, 1) * (Size) ngroups;
	buckets = palloc(max_buckets * sizeof(MapDimBucket));
	while (ht_cap < max_buckets * 2)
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
		Datum		rvals[SCOPE_DIM_GROUPS_MAX];
		bool		rnulls[SCOPE_DIM_GROUPS_MAX];

		CHECK_FOR_INTERRUPTS();
		if (cnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, keys, dim_slot, inexact))
		{
			if (*inexact)
				return;
			continue;
		}
		if (!resolve_dim_out(sp, sc, ext, keys, dim_slot, rvals, rnulls, inexact))
		{
			if (*inexact)
				return;
			continue;
		}
		for (int s = 0; s < sp->nmap_active; s++)
		{
			const int	attno = sp->map_slots[s];
			MapDimBucket *b;

			if (gm[attno].nn == 0)
				continue;
			b = find_map_dim_bucket(sp, ext, buckets, &nb, ht, ht_cap - 1, slot_grp[s], rvals, rnulls, true);
			map_dim_accumulate(sp, sc, dx, ext, cube->shape, keys, dim_slot, cnt, gm, ge, attno, b, inexact);
			if (*inexact)
				return;
		}
	}
	if (has_dist && nb > 0)
	{
		count_dim_distinct(sp, sc, dx, ext, cube, bucket, grain, dim_slot, slot_grp, buckets, &nb, ht, ht_cap - 1, inexact);
		if (*inexact)
			return;
	}
	if (nb == 0)
	{
		if (!grouped)
			emit_zero_map_row(sp, key, emit, arg);
		return;
	}
	for (uint32 bi = 0; bi < nb; bi++)
	{
		const MapDimBucket *b = &buckets[bi];
		Datum	   *v;
		bool	   *n;

		if (!b->has_rows)
			continue;
		v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
		n = palloc0(Max(sp->ncols, 1) * sizeof(bool));
		for (int i = 0; i < sp->ncols; i++)
		{
			const int	c = sp->col[i];
			const int	mkidx = scope_col_map_key_idx(c);
			const int	didx = scope_col_dim_idx(c);
			const int	kridx = scope_col_key_rel_idx(c);

			if (mkidx >= 0)
				fill_map_key_col(sp, grp_rep[b->grp_idx], mkidx, &v[i], &n[i]);
			else if (c == SCOPE_COL_KEY)
				v[i] = key;
			else if (c == SCOPE_COL_MONTH)
				v[i] = sift_f2_scope_bucket_datum(sp, grain, bucket);
			else if (didx >= 0)
			{
				n[i] = b->out_nulls[didx];
				v[i] = b->out_vals[didx];
			}
			else if (kridx >= 0 && ext != NULL && ext->cur_kr_vals != NULL)
			{
				n[i] = ext->cur_kr_nulls[kridx];
				v[i] = ext->cur_kr_vals[kridx];
			}
			else if (c <= SCOPE_COL_PERIOD && c > SCOPE_COL_PERIOD - SCOPE_PERIOD_LABELS_MAX)
				n[i] = false;
			else
			{
				const SiftAggCall *a = &sp->agg[c];
				const bool	is_map = (sp->map_agg_mask & (UINT32_C(1) << c)) != 0;
				const int	use_att = is_map ? sp->map_slots[grp_rep[b->grp_idx]] : a->arg.attno;
				const bool	sf = a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT_DISTINCT &&
					(((cube->shape.float_meas >> use_att) & 1) != 0);

				v[i] = map_dim_agg_datum(a, &b->aggs[c], sf, &n[i]);
			}
		}
		emit(arg, v, n);
	}
}
