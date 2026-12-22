/*
 * col/f2/agg/scope/run_map_each.c - O(1) executor for CROSS JOIN LATERAL jsonb_each(map)
 * queries over complete SiftScopeMapMeasures slots, with optional dim rollups and
 * SEC_SCOPE_ENTITY_MONTH per-slot distinct entity counts.
 */
/* check-memory: allow-allocs bounded to <= 32 map slots and cube rollup groups */
#include "postgres.h"
#include "core/bounds.h"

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
#include "col/f2/cube/leaf_f8.h"
#include "col/f2/cube/span.h"
#include "col/f2/scope/int.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/memtrack.h"

#define SIFT_MAP_DIST_MEMBERS	DIST_FALLBACK_MAX_MEMBERS

#include "col/f2/agg/scope/acc.h"

typedef struct MapDimBucket
{
	int			grp_idx;
	Datum	   *out_vals;
	bool	   *out_nulls;
	bool		has_rows;
	ScopeAggAcc  *aggs;
} MapDimBucket;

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

int
sift_f2_scope_build_slot_groups(const ScopeSpec *sp, int *slot_grp, int *grp_rep)
{
	int			ng = 0;

	for (int i = 0; i < sp->nmap_active; i++)
	{
		const List *vi = sp->nmap_groups > 0 ? list_nth(sp->map_slot_vals, i) : NIL;
		int			found = -1;

		for (int g = 0; g < ng && found < 0; g++)
			if (sp->nmap_groups == 0 || sift_agg_scope_const_lists_equal(vi, list_nth(sp->map_slot_vals, grp_rep[g])))
				found = g;
		if (found < 0)
		{
			Assert(ng < SIFT_SCOPE_LAYOUT_MEAS);
			found = ng;
			grp_rep[ng++] = i;
		}
		slot_grp[i] = found;
	}
	return ng;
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
		const bool	is_cnt = c >= 0 && (sp->agg[c].kind == SAGG_COUNT_STAR ||
										sp->agg[c].kind == SAGG_COUNT || sp->agg[c].kind == SAGG_COUNT_DISTINCT);

		if (is_cnt || c == SCOPE_COL_KEYS)
			v[i] = Int64GetDatum(0);
		else if (c == SCOPE_COL_KEY)
			v[i] = key;
		else
			n[i] = true;
	}
	emit(arg, v, n);
}

void
sift_f2_scope_merge_minmax(int64 *minp, int64 *maxp, int64 smin, int64 smax, bool flt, bool first)
{
	if (first)
		*minp = smin, *maxp = smax;
	else if (flt)
	{
		if (sift_f8_cmp(scope_bits_double(smin), scope_bits_double(*minp)) < 0)
			*minp = smin;
		if (sift_f8_cmp(scope_bits_double(smax), scope_bits_double(*maxp)) > 0)
			*maxp = smax;
	}
	else
	{
		if (smin < *minp)
			*minp = smin;
		if (smax > *maxp)
			*maxp = smax;
	}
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
	sift_f2_scope_merge_minmax(&dst->min, &dst->max, src->min, src->max, (dst->zflags & SIFT_SLA_FLOAT) != 0, false);
	if (dst->zflags & SIFT_SLA_FLOAT)
		sift_scube_leaf_add_f(dst, src->sum_f);
	else
		dst->sum += src->sum;
	if ((dst->zflags & SIFT_SLA_BINS) && (src->zflags & SIFT_SLA_BINS))
		for (int b = 0; b < 5; b++)
			dst->bin_n[b] += src->bin_n[b];
	else
		dst->zflags &= ~SIFT_SLA_BINS;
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
		if (w == NULL || !w->ranged)
			return true;
		if (!whole_month_win(w))
			return false;
		if (w->has_lo && w->first > *mo_lo)
			*mo_lo = w->first;
		if (!w->hi_max && w->last < *mo_hi)
			*mo_hi = w->last;
		return *mo_lo <= *mo_hi;
	}
	if (w == NULL || !w->ranged)
		return (*mo_lo = *mo_hi = SIFT_SCOPE_NO_MONTH), true;
	if (!whole_month_win(w))
		return false;
	*mo_lo = w->has_lo ? w->first : (SIFT_SCOPE_NO_MONTH + 1);
	*mo_hi = w->hi_max ? INT32_MAX : w->last;
	return true;
}

bool
sift_f2_scope_can_ent_month_dist(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeMonthWindow *w,
								 ScopeTimeGrain grain, int32 bucket, const SiftScopeCubeAcc *cube,
								 int32 *mo_lo, int32 *mo_hi, const int64 **ids_out, uint32 *nent_out)
{
	const SiftF2ScopeParts *p = sc != NULL ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;

	if (p == NULL || !(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) || sc->meta.entity_month.len == 0 ||
		p->need_summary_excl || (!sp->has_dim_usage && (sc->nchanged > 0 || p->any_dirty || p->added != NULL)) ||
		cube->shape.ndsets == 0 || cube->dset[0] == NULL || cube->dset[0]->overflow ||
		cube->dset[0]->n > SIFT_MAP_DIST_MEMBERS ||
		!map_dim_dist_months(sp, w, grain, bucket, mo_lo, mo_hi))
		return false;
	*ids_out = sift_scube_dset_ids(cube, 0, nent_out);
	return true;
}

static bool
map_dim_dist_days(const ScopeSpec *sp, const SiftScopeMonthWindow *w, ScopeTimeGrain grain, int32 bucket,
				  int32 *day_lo, int32 *day_hi)
{
	int64		c_lo = PG_INT64_MIN,
				c_hi = PG_INT64_MAX;
	bool		has_lo = false,
				has_hi = false;
	int32		d_lo,
				d_hi;

	if (sp->by_month)
	{
		int32		m_lo,
					m_hi;

		if (grain == SCOPE_GRAIN_MONTH)
			m_lo = m_hi = bucket;
		else if (grain == SCOPE_GRAIN_QUARTER)
			m_lo = bucket * 3, m_hi = m_lo + 2;
		else if (grain == SCOPE_GRAIN_YEAR)
			m_lo = (bucket - 2000) * 12, m_hi = m_lo + 11;
		else
			return false;
		c_lo = sift_scope_month_start(m_lo);
		c_hi = sift_scope_month_end(m_hi);
		has_lo = has_hi = true;
	}
	if (w != NULL && w->ranged)
	{
		if (w->has_lo && (!has_lo || w->lo > c_lo))
			c_lo = w->lo, has_lo = true;
		if (!w->hi_max && (!has_hi || w->hi < c_hi))
			c_hi = w->hi, has_hi = true;
	}
	if (!has_lo || !has_hi || c_lo >= c_hi ||
		c_lo < INT64CONST(-200000000000000000) || c_hi > INT64CONST(9000000000000000000))
		return false;
	d_lo = sift_scope_day_of(c_lo);
	d_hi = sift_scope_day_of(c_hi - 1);
	if (c_lo != sift_scope_day_start(d_lo) || c_hi != sift_scope_day_end(d_hi) || d_lo > d_hi)
		return false;
	*day_lo = d_lo;
	*day_hi = d_hi;
	return true;
}

static bool
compute_map_each_dist(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
					  ScopeTimeGrain grain, int32 month, const SiftScopeCubeAcc *c, int d1m,
					  const int *slot_grp, int ngroups, uint64 *grp_dist, bool *inexact)
{
	uint32		grp_masks[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_idx[SIFT_SCOPE_LAYOUT_MEAS];
	int			ngrps = 0;
	uint32		need_mask = 0;
	int32		mo_lo = 0,
				mo_hi = 0;
	const int64 *ids = NULL;
	uint32		nent = 0;

	memset(grp_dist, 0, (Size) ngroups * sizeof(uint64));
	for (int g = 0; g < ngroups; g++)
	{
		uint32		gm = 0;
		bool		any_zero_nnull = false;
		int			nslots_in_g = 0;
		int			only_attno = -1;

		for (int s = 0; s < sp->nmap_active; s++)
		{
			const int	attno = sp->map_slots[s];

			if (slot_grp[s] != g || c->row_count <= c->leaf[attno].nnull)
				continue;
			gm |= UINT32_C(1) << attno;
			nslots_in_g++;
			only_attno = attno;
			if (c->leaf[attno].nnull == 0)
				any_zero_nnull = true;
		}
		if (gm == 0)
			continue;
		if (sp->by_member)
			grp_dist[g] = 1;
		else if (any_zero_nnull)
		{
			if (c->shape.ndsets == 0 || (c->dset[0] != NULL && c->dset[0]->overflow))
				return !(*inexact = true);
			grp_dist[g] = sift_scube_distinct(c, 0);
		}
		else if (nslots_in_g == 1 && c->shape.ndsets >= 2 && only_attno == d1m)
		{
			if (c->dset[1] != NULL && c->dset[1]->overflow)
				return !(*inexact = true);
			grp_dist[g] = sift_scube_distinct(c, 1);
		}
		else
		{
			if (ngrps >= SIFT_SCOPE_LAYOUT_MEAS)
				return !(*inexact = true);
			grp_masks[ngrps] = gm;
			grp_idx[ngrps++] = g;
			need_mask |= gm;
		}
	}
	if (ngrps == 0)
		return true;
	if (!sift_f2_scope_can_ent_month_dist(sp, sc, w, grain, month, c, &mo_lo, &mo_hi, &ids, &nent))
	{
		const SiftF2ScopeParts *p = sc != NULL ? (const SiftF2ScopeParts *) sc->entity.arg : NULL;
		int32		d_lo = 0,
					d_hi = 0;

		if (p == NULL || !(sc->meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) ||
			!(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) || sc->meta.entity_month.len == 0 ||
			p->need_summary_excl || sc->nchanged > 0 || p->any_dirty || p->added != NULL ||
			c->shape.ndsets == 0 || c->dset[0] == NULL || c->dset[0]->overflow ||
			c->dset[0]->n > SIFT_MAP_DIST_MEMBERS ||
			!map_dim_dist_days(sp, w, grain, month, &d_lo, &d_hi))
			return !(*inexact = true);
		ids = sift_scube_dset_ids(c, 0, &nent);
		for (uint32 ei = 0; ei < nent; ei++)
		{
			bool		any_row = false,
						unknown = false;
			uint32		present_mask = 0,
						skip_mask = 0;

			CHECK_FOR_INTERRUPTS();
			if (!sift_scope_entity_month_day_presence(&sc->meta, (int64) ids[ei], d_lo, d_hi, true, sp->excl_col == 0,
													  need_mask, grp_masks, ngrps, &any_row, &present_mask, &skip_mask, &unknown))
			{
				if (unknown)
					return !(*inexact = true);
				continue;
			}
			if (unknown || (skip_mask & need_mask))
				return !(*inexact = true);
			for (int i = 0; i < ngrps; i++)
				if (present_mask & grp_masks[i])
					grp_dist[grp_idx[i]]++;
		}
		return true;
	}
	for (uint32 ei = 0; ei < nent; ei++)
	{
		uint32		present_mask = 0,
					skip_mask = 0;

		CHECK_FOR_INTERRUPTS();
		if (!sift_scope_entity_month_presence(&sc->meta, (int64) ids[ei], mo_lo, mo_hi, true, sp->excl_col == 0,
											  need_mask, grp_masks, ngrps, &present_mask, &skip_mask))
			continue;
		if (skip_mask & need_mask)
			return !(*inexact = true);
		for (int i = 0; i < ngrps; i++)
			if (present_mask & grp_masks[i])
				grp_dist[grp_idx[i]]++;
	}
	return true;
}

void
sift_f2_scope_map_each_emit(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
							ScopeTimeGrain grain, int d1m, Datum key, int32 month,
							const SiftScopeCubeAcc *c, const Datum *kr_vals, const bool *kr_nulls,
							int64 merged_keys, Datum member_key_datum, TupleDesc tdesc,
							SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS];
	uint64		grp_dist[SIFT_SCOPE_LAYOUT_MEAS];
	int			ngroups;
	bool		has_dist = false;
	bool		emitted = false;

	(void) tdesc;
	if (sp->nmap_active == 0 || c->row_count == 0)
	{
		if (sift_f2_scope_is_scalar(sp))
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
	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind == SAGG_COUNT_DISTINCT)
		{
			has_dist = true;
			break;
		}
	ngroups = sift_f2_scope_build_slot_groups(sp, slot_grp, grp_rep);
	if (has_dist && !compute_map_each_dist(sc, sp, w, grain, month, c, d1m, slot_grp, ngroups, grp_dist, inexact))
		return;
	for (int g = 0; g < ngroups; g++)
	{
		SiftScopeLeafAgg syn_leaf = {0};
		SiftScopeCubeAcc syn = {.leaf = &syn_leaf};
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
		if (syn.leaf[0].zflags & SIFT_SLA_SKIP)
			return (void) (*inexact = true);
		if (ngroups != sp->nmap_active)
		{
			syn.shape = c->shape;
			syn.shape.nmeas = 1;
			syn.shape.float_meas = (syn.leaf[0].zflags & SIFT_SLA_FLOAT) ? 1U : 0U;
			syn.shape.bin_meas = (syn.leaf[0].zflags & SIFT_SLA_BINS) ? 1U : 0U;
			use_c = &syn;
		}
		if (sp->nbin_bands > 0)
		{
			const SiftScopeLeafAgg *l = &use_c->leaf[ngroups != sp->nmap_active ? 0 : use_attno];

			if (!(l->zflags & SIFT_SLA_BINS))
				return (void) (*inexact = true);
			emitted |= sift_f2_scope_bin_band_emit_leaf(sp, grain, key, month, l, grp_rep[g],
														kr_vals, kr_nulls, member_key_datum, emit, arg);
			continue;
		}
		v = palloc0(Max(sp->ncols, 1) * sizeof(Datum));
		n = palloc0(Max(sp->ncols, 1) * sizeof(bool));
		for (int i = 0; i < sp->ncols; i++)
		{
			const int	ci = sp->col[i];
			const int	mkidx = scope_col_idx(ci, SCOPE_COL_MAP_KEY);
			const int	kridx = scope_col_idx(ci, SCOPE_COL_KEY_REL_GROUP);

			if (mkidx >= 0)
				fill_map_key_col(sp, grp_rep[g], mkidx, &v[i], &n[i]);
			else if (kridx >= 0 && kr_vals != NULL)
			{
				n[i] = kr_nulls[kridx];
				v[i] = kr_vals[kridx];
			}
			else if (scope_col_idx(ci, SCOPE_COL_PERIOD) >= 0)
				n[i] = false;
			else if (ci >= 0)
			{
				SiftAggCall call = sp->agg[ci];
				uint64		dval = 0;
				bool		is_dist = false;
				const bool	is_map = ci < 32 && ((sp->map_agg_mask >> ci) & 1U) != 0;
				const SiftScopeCubeAcc *agg_c = is_map ? use_c : c;

				if (!is_map && call.kind != SAGG_COUNT_STAR && (nslots_in_g > 1 || c->leaf[use_attno].nnull > 0))
				{
					*inexact = true;
					return;
				}
				if (is_map && call.kind == SAGG_COUNT_DISTINCT)
				{
					v[i] = Int64GetDatum((int64) grp_dist[g]);
					continue;
				}
				if (is_map)
				{
					if (call.kind == SAGG_COUNT_STAR)
						call.kind = SAGG_COUNT;
					call.arg.attno = ngroups != sp->nmap_active ? 0 : use_attno;
				}
				if (!sift_f2_scope_col_check(sc, sp, w, grain, month, &call, agg_c, d1m, &dval, &is_dist))
				{
					*inexact = true;
					return;
				}
				v[i] = is_dist ? Int64GetDatum((int64) dval) : sift_f2_scope_agg_datum(&call, agg_c, &n[i]);
			}
			else if (sift_f2_scope_fill_common_col(sp, grain, key, month, member_key_datum, ci, &v[i]))
				;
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
	if (!emitted && sift_f2_scope_is_scalar(sp))
		emit_zero_map_row(sp, key, emit, arg);
}

static uint32
map_dim_vals_hash(const ScopeSpec *sp, const SiftScopeDimExt *ext,
				  const Datum *vals, const bool *nulls)
{
	uint32		hash = 0;

	for (int i = 0; i < sp->ngroup_key_dims; i++)
	{
		const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;
		const uint32 h = nulls[i] ? UINT32_C(0x9e3779b9) :
			DatumGetUInt32(FunctionCall1Coll(ext->groups[i].hash, coll, vals[i]));

		hash ^= sift_fmix64((uint64) h + (uint64) (i + 1) * UINT64_C(0x9e3779b97f4a7c15));
	}
	return hash;
}

static uint32
map_dim_bucket_hash(const ScopeSpec *sp, const SiftScopeDimExt *ext, int grp_idx,
					const Datum *vals, const bool *nulls)
{
	return (uint32) sift_fmix64((uint64) grp_idx) ^ map_dim_vals_hash(sp, ext, vals, nulls);
}

static MapDimBucket *
find_map_dim_bucket_h(const ScopeSpec *sp, const SiftScopeDimExt *ext, MapDimBucket *buckets,
					  uint32 *nb, uint32 *ht, uint32 ht_mask, int grp_idx, uint32 vals_hash,
					  const Datum *vals, const bool *nulls, bool create)
{
	const uint32 hash = (uint32) sift_fmix64((uint64) grp_idx) ^ vals_hash;
	uint32		h = hash & ht_mask;

	while (ht[h] != 0)
	{
		MapDimBucket *b = &buckets[ht[h] - 1];
		bool		same = b->grp_idx == grp_idx;

		for (int i = 0; same && i < sp->ngroup_key_dims; i++)
		{
			const Oid	coll = OidIsValid(ext->groups[i].coll) ? ext->groups[i].coll : DEFAULT_COLLATION_OID;

			if (b->out_nulls[i] != nulls[i] ||
				(!nulls[i] && !DatumGetBool(FunctionCall2Coll(ext->groups[i].eq, coll, b->out_vals[i], vals[i]))))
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
		b->out_vals = palloc_array(Datum, sp->ngroup_dims);
		b->out_nulls = palloc_array(bool, sp->ngroup_dims);
		for (int i = 0; i < sp->ngroup_dims; i++)
			b->out_vals[i] = vals[i], b->out_nulls[i] = nulls[i];
		b->has_rows = false;
		b->aggs = palloc0(Max(sp->naggs, 1) * sizeof(ScopeAggAcc));
		ht[h] = ++(*nb);
		return b;
	}
}

static MapDimBucket *
find_map_dim_bucket(const ScopeSpec *sp, const SiftScopeDimExt *ext, MapDimBucket *buckets,
					uint32 *nb, uint32 *ht, uint32 ht_mask, int grp_idx,
					const Datum *vals, const bool *nulls, bool create)
{
	return find_map_dim_bucket_h(sp, ext, buckets, nb, ht, ht_mask, grp_idx,
								 map_dim_vals_hash(sp, ext, vals, nulls), vals, nulls, create);
}

void
sift_f2_scope_map_dim_acc(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
						  const SiftScopeDimExt *ext, SiftScopeShape shape,
						  const int64 *keys, const int *dim_slot, uint64 cnt, const SiftScopeGroupM *gm,
						  const SiftScopeGroupExt *ge, const SiftScopeGroupBins *gb, int attno,
						  ScopeAggAcc *aggs, bool *has_rows, bool *inexact)
{
	*has_rows = true;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = sp->map_each && j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;
		const int	use_att = is_map ? attno : a->arg.attno;
		const SiftScopeGroupM *m;

		if (a->kind == SAGG_COUNT_DISTINCT)
			continue;
		if (a->fclause != 0 && !sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, a->fclause, keys, dim_slot, inexact))
		{
			if (*inexact) return;
			continue;
		}
		if (a->kind == SAGG_COUNT_STAR)
		{
			aggs[j].cnt += is_map ? gm[attno].nn : cnt;
			continue;
		}
		if (sp->map_each && !is_map && gm[attno].nn < cnt)
			return (void) (*inexact = true);
		m = &gm[use_att];
		if (a->fclause >= 1 && a->fclause <= 63)
		{
			aggs[j].cnt += sift_f2_scope_ext_bin_cnt(shape, gb, gm, use_att, cnt, a->fclause, !is_map);
			continue;
		}
		if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			if (m->nn > 0 && ge != NULL)
			{
				const SiftScopeGroupExt *e = &ge[use_att];

				sift_f2_scope_merge_minmax(&aggs[j].min_bits, &aggs[j].max_bits, e->min, e->max,
										   ((shape.float_meas >> use_att) & 1) != 0, aggs[j].cnt == 0);
				aggs[j].cnt += m->nn;
			}
			continue;
		}
		aggs[j].cnt += m->nn;
		if ((shape.float_meas >> use_att) & 1)
		{
			if (!sift_scube_f8_add(&aggs[j].sum_f, m->sum_f))
				return (void) (*inexact = true);
		}
		else
			aggs[j].sum += m->sum;
	}
}

void
sift_f2_scope_read_ent_cube(SiftF2Scope *sc, const ScopeSpec *sp, int64 id,
							int32 mo_lo, int32 mo_hi, SiftScopeSpan span, const SiftScopeCubeAcc *cube, SiftScopeCubeAcc *ec)
{
	const SiftF2ScopeParts *p = sc->entity.arg;
	SiftScopeShape shape = cube->shape;

	shape.ndsets = 0;
	if (!sift_scope_entity_month_cube(&sc->meta, id, mo_lo, mo_hi, true, sp->excl_col == 0, shape, ec))
		sift_scube_init(ec, shape);
	if (p->gone != NULL)
	{
		SiftScopeCubeAcc gone;
		SiftF2sSink sink = {.shape = ec->shape,.bin_cut = p->sc->bin_cut,.one = &gone};

		sift_scube_init(&gone, ec->shape);
		sift_f2s_rowset_member_sink(p->gone, id, span, &sink);
		if (gone.row_count > 0)
			(void) sift_scube_sub(ec, &gone);
		sift_scube_free(&gone);
	}
	sift_f2s_rowset_member_sink(p->added, id, span,
		&(SiftF2sSink) {.shape = ec->shape,.bin_cut = p->sc->bin_cut,.one = ec});
}

const SiftScopeDim *
sift_f2_scope_ent_dim_view(const ScopeSpec *sp, const SiftScopeCubeAcc *ec)
{
	const SiftScopeDim *esd = sp->use_rollup >= 0 ?
		((uint32) sp->use_rollup < ec->shape.nrollups ? &ec->rollup[sp->use_rollup] : NULL) :
		((uint32) pg_rightmost_one_pos32(sp->dim_mask) < ec->shape.ndims ? &ec->dim[pg_rightmost_one_pos32(sp->dim_mask)] : NULL);

	return (esd != NULL && !esd->overflow) ? esd : NULL;
}

static bool
count_dim_distinct(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
				   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube, int32 bucket, ScopeTimeGrain grain,
				   const int *dim_slot, const int *slot_grp, MapDimBucket *buckets, uint32 *nb,
				   uint32 *ht, uint32 ht_mask, bool *inexact)
{
	int32		mo_lo,
				mo_hi;
	uint32		nent = 0;
	const int64 *ids;
	SiftScopeSpan span;
	MemoryContext scratch;
	MemoryContext old;
	Datum	   *rvals = palloc_array(Datum, sp->ngroup_dims);
	bool	   *rnulls = palloc_array(bool, sp->ngroup_dims);

	if (!sift_f2_scope_can_ent_month_dist(sp, sc, ext->w_cur, grain, bucket, cube, &mo_lo, &mo_hi, &ids, &nent))
		return !(*inexact = true);
	span = mo_lo == SIFT_SCOPE_NO_MONTH ? SIFT_SPAN_ALL : sift_scope_span_months(mo_lo, mo_hi);
	if (!sift_f2s_prepare_gone(sc->entity.arg, span))
		return !(*inexact = true);
	scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift map distinct entity");
	old = MemoryContextSwitchTo(scratch);
	for (uint32 ei = 0; ei < nent && !*inexact; ei++)
	{
		SiftScopeCubeAcc ec;
		const SiftScopeDim *esd;
		uint32		enk;
		Size		ersz;

		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(scratch);
		sift_f2_scope_read_ent_cube(sc, sp, (int64) ids[ei], mo_lo, mo_hi, span, cube, &ec);
		if (ec.row_count == 0)
		{
			sift_scube_free(&ec);
			continue;
		}
		esd = sift_f2_scope_ent_dim_view(sp, &ec);
		if (esd == NULL)
		{
			*inexact = true;
			sift_scube_free(&ec);
			break;
		}
		enk = esd->nk;
		ersz = sift_rec_size(&ec.shape, enk);
		for (uint32 i = 0; i < esd->ngroups && !*inexact; i++)
		{
			const char *rec = esd->groups + (Size) i * ersz;
			const int64 *ekeys = (const int64 *) rec;
			const uint64 ecnt = *(const uint64 *) (rec + (Size) enk * sizeof(int64));
			const SiftScopeGroupM *egm = (const SiftScopeGroupM *) (rec + (Size) (enk + 1) * sizeof(int64));



			if (ecnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, ekeys, dim_slot, inexact) ||
				!sift_f2_scope_resolve_dim_out(sp, sc, ext, ekeys, dim_slot, rvals, rnulls, inexact))
				continue;
			for (int s = 0; s < sp->nmap_active && !*inexact; s++)
			{
				const int	attno = sp->map_slots[s];
				MapDimBucket *b;

				if ((uint32) attno >= ec.shape.nmeas || (ec.leaf[attno].zflags & SIFT_SLA_SKIP))
				{
					*inexact = true;
					break;
				}
				if (egm[attno].nn == 0 ||
					(b = find_map_dim_bucket(sp, ext, buckets, nb, ht, ht_mask, slot_grp[s], rvals, rnulls, false)) == NULL)
					continue;
				for (int j = 0; j < sp->naggs && !*inexact; j++)
				{
					const bool	is_map = j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;

					if (sp->agg[j].kind != SAGG_COUNT_DISTINCT)
						continue;
					if (!is_map && sp->agg[j].fclause == SCOPE_FCLAUSE_DIST_NOTNULL)
					{
						*inexact = true;
						break;
					}
					if (sp->agg[j].fclause != 0 && !(sp->agg[j].fclause & SCOPE_FCLAUSE_DIST_NOTNULL) &&
						!sift_f2_scope_ext_filter_matches(sp, sc, dx, ext, j, sp->agg[j].fclause, ekeys, dim_slot, inexact))
						continue;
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
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return !*inexact;
}

bool
sift_f2_scope_dim_setup(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						const SiftScopeDim **sd_out, uint32 *nk_out, int *dim_slot, bool *has_dist_out)
{
	const SiftScopeDim *sd;
	uint32		nk;
	bool		needs_mm = false;

	if (sp->map_each)
		for (int s = 0; s < sp->nmap_active; s++)
			if ((uint32) sp->map_slots[s] >= cube->shape.nmeas || (cube->leaf[sp->map_slots[s]].zflags & SIFT_SLA_SKIP))
				return false;
	for (int j = 0; j < sp->naggs; j++)
	{
		const SiftAggCall *a = &sp->agg[j];
		const bool	is_map = sp->map_each && j < 32 && ((sp->map_agg_mask >> j) & 1U) != 0;

		needs_mm |= (a->kind == SAGG_MIN || a->kind == SAGG_MAX);
		*has_dist_out |= (a->kind == SAGG_COUNT_DISTINCT);
		if (!is_map && a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT_DISTINCT &&
			((uint32) a->arg.attno >= cube->shape.nmeas || (cube->leaf[a->arg.attno].zflags & SIFT_SLA_SKIP)))
			return false;
		if (a->fclause >= 1 && a->fclause <= 63)
		{
			if (is_map)
			{
				for (int s = 0; s < sp->nmap_active; s++)
					if (!sift_f2_scope_ext_bin_ok(cube, sp->map_slots[s]))
						return false;
			}
			else if (!sift_f2_scope_ext_bin_ok(cube, a->arg.attno))
				return false;
		}
	}
	if (needs_mm && !cube->shape.minmax)
		return false;
	if (!sift_f2_scope_select_dim(cube, sp->use_rollup, sp->dim_mask, &sd, &nk, NULL, dim_slot))
		return false;
	for (int f = 0; f < sp->ndim_filters; f++)
		if (dim_slot[sp->dim_filters[f].dim] < 0)
			return false;
	for (int i = 0; i < sp->ngroup_dims; i++)
		if (dim_slot[sp->dim_groups[i].dim] < 0)
			return false;
	for (int j = 0; j < sp->naggs; j++)
	{
		const int	fc = sp->agg[j].fclause;
		const int	ad = (fc & SCOPE_FCLAUSE_ARR_FLAG) ? ((fc >> 4) & 0x7) :
			(ext != NULL && (fc & SCOPE_FCLAUSE_DIM_TAG_MASK) != 0) ? SCOPE_FCLAUSE_DIM_DIM(fc) : -1;

		if (ad >= 0 && dim_slot[ad] < 0)
			return false;
	}
	*sd_out = sd;
	*nk_out = nk;
	return true;
}

void
sift_f2_scope_map_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
						   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
						   Datum key, int32 bucket, ScopeTimeGrain grain,
						   SiftScopeEmitRow emit, void *arg, bool *inexact)
{
	sift_phase_visit(sift_resource_id(agg_scope_map, scope_map_dim_emit_visits, count));
	const SiftScopeDim *sd;
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	int			slot_grp[SIFT_SCOPE_LAYOUT_MEAS];
	int			grp_rep[SIFT_SCOPE_LAYOUT_MEAS];
	uint32		nk, ht_cap = 16, nb = 0;
	uint32	   *ht;
	MapDimBucket *buckets;
	Size		rsz;
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	const Size	entry = sizeof(MapDimBucket) + sp->ngroup_dims * (sizeof(Datum) + sizeof(bool)) +
		Max(sp->naggs, 1) * sizeof(ScopeAggAcc) + 3 * MAXIMUM_ALIGNOF;
	bool		has_dist = false;
	Datum	   *rvals = palloc_array(Datum, sp->ngroup_dims);
	bool	   *rnulls = palloc_array(bool, sp->ngroup_dims);

	if (sp->nmap_active == 0 || cube->row_count == 0)
	{
		if (sift_f2_scope_is_scalar(sp))
			emit_zero_map_row(sp, key, emit, arg);
		return;
	}
	if (!sift_f2_scope_dim_setup(sp, ext, cube, &sd, &nk, dim_slot, &has_dist))
	{
		*inexact = true;
		return;
	}
	if (ht_cap / 2 * (entry + 2 * sizeof(uint32)) > budget)
		return (void) (*inexact = true);
	sift_f2_scope_build_slot_groups(sp, slot_grp, grp_rep);
	rsz = sift_rec_size(&cube->shape, nk);
	buckets = palloc_array(MapDimBucket, ht_cap / 2);
	ht = palloc0_array(uint32, ht_cap);
	for (uint32 i = 0; i < sd->ngroups; i++)
	{
		const SiftScopeRecView rv = sift_rec_view(&cube->shape, sd->groups + (Size) i * rsz, nk);



		CHECK_FOR_INTERRUPTS();
		if (rv.cnt == 0 || !sift_f2_scope_ext_cell_matches(sp, sc, dx, rv.keys, dim_slot, inexact))
		{
			if (*inexact) return;
			continue;
		}
		if (!sift_f2_scope_resolve_dim_out(sp, sc, ext, rv.keys, dim_slot, rvals, rnulls, inexact))
		{
			if (*inexact) return;
			continue;
		}
		{
			const uint32 vhash = map_dim_vals_hash(sp, ext, rvals, rnulls);

			for (int s = 0; s < sp->nmap_active; s++)
			{
				const int	attno = sp->map_slots[s];
				MapDimBucket *b;

				if (rv.gm[attno].nn == 0)
					continue;
				b = find_map_dim_bucket_h(sp, ext, buckets, &nb, ht, ht_cap - 1, slot_grp[s], vhash, rvals, rnulls, false);
				if (!b)
				{
					if (nb == ht_cap / 2)
					{
						if ((Size) ht_cap * (entry + 2 * sizeof(uint32) + sizeof(MapDimBucket) / 2) > budget)
							return (void) (*inexact = true);
						pfree(ht);
						buckets = repalloc_array(buckets, MapDimBucket, ht_cap);
						ht_cap *= 2;
						ht = palloc0_array(uint32, ht_cap);
						for (uint32 k = 0; k < nb; k++)
						{
							const MapDimBucket *item = &buckets[k];
							uint32		h = map_dim_bucket_hash(sp, ext, item->grp_idx, item->out_vals, item->out_nulls) & (ht_cap - 1);

							while (ht[h])
								h = (h + 1) & (ht_cap - 1);
							ht[h] = k + 1;
						}
					}
					b = find_map_dim_bucket_h(sp, ext, buckets, &nb, ht, ht_cap - 1, slot_grp[s], vhash, rvals, rnulls, true);
				}
				sift_f2_scope_map_dim_acc(sp, sc, dx, ext, cube->shape, rv.keys, dim_slot, rv.cnt, rv.gm, rv.ge, rv.gb, attno, b->aggs, &b->has_rows, inexact);
				if (*inexact) return;
			}
		}
	}
	if (has_dist && nb > 0 &&
		!count_dim_distinct(sp, sc, dx, ext, cube, bucket, grain, dim_slot, slot_grp, buckets, &nb, ht, ht_cap - 1, inexact))
		return;
	if (nb == 0)
	{
		if (sift_f2_scope_is_scalar(sp)) emit_zero_map_row(sp, key, emit, arg);
		return;
	}
	for (uint32 bi = 0; bi < nb; bi++)
	{
		const MapDimBucket *b = &buckets[bi];
		Datum	   *v;
		bool	   *n;

		if (!b->has_rows) continue;
		v = palloc0(Max(sp->ncols, 1) * sizeof(Datum)), n = palloc0(Max(sp->ncols, 1) * sizeof(bool));
		for (int i = 0; i < sp->ncols; i++)
		{
			const int	c = sp->col[i], mkidx = scope_col_idx(c, SCOPE_COL_MAP_KEY), didx = scope_col_idx(c, SCOPE_COL_DIM), kridx = scope_col_idx(c, SCOPE_COL_KEY_REL_GROUP);

			if (mkidx >= 0)
				fill_map_key_col(sp, grp_rep[b->grp_idx], mkidx, &v[i], &n[i]);
			else if (c == SCOPE_COL_KEY || c == SCOPE_COL_MEMBER)
				v[i] = key;
			else if (c == SCOPE_COL_MONTH)
				v[i] = sift_f2_scope_bucket_datum(sp, grain, bucket);
			else if (didx >= 0)
				n[i] = b->out_nulls[didx], v[i] = b->out_vals[didx];
			else if (kridx >= 0 && ext != NULL && ext->cur_kr_vals != NULL)
				n[i] = ext->cur_kr_nulls[kridx], v[i] = ext->cur_kr_vals[kridx];
			else if (scope_col_idx(c, SCOPE_COL_PERIOD) >= 0)
				n[i] = false;
			else
			{
				const SiftAggCall *a = &sp->agg[c];
				const bool	is_map = c >= 0 && c < 32 && ((sp->map_agg_mask >> c) & 1U) != 0;
				const int	use_att = is_map ? sp->map_slots[grp_rep[b->grp_idx]] : a->arg.attno;
				const bool	sf = a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT_DISTINCT &&
					(((cube->shape.float_meas >> use_att) & 1) != 0);

				v[i] = sift_scope_acc_datum(a, &b->aggs[c], sf, true, &n[i]);
			}
		}
		emit(arg, v, n);
	}
}
