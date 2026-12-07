/*
 * col/f2/agg/two_scope/collect.c - read scope summary cubes, dim/rollup groups, and entity_month distinct sets.
 */
/* check-memory: allow-allocs bounded to dim buckets and distinct entity sets of one statement */
#include "postgres.h"

#include "datatype/timestamp.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/memutils.h"

#include "col/f2/agg/preagg.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "col/f2/agg/two_scope/int.h"
#include "col/f2/cube/span.h"
#include "col/f2/scope/dims_int.h"
#include "core/cmp.h"
#include "core/hash.h"

void
two_scope_prepare_dim_filters(TwoScopePlan *tp, const SiftF2Scope *sc)
{
	for (int f = 0; f < tp->ndflt; f++)
	{
		DimFilter  *df = &tp->dflt[f];
		const SiftColPred *pr = &tp->preds[df->pred_idx];

		if (!df->is_str)
			continue;
		if (pr->op == SIFT_COLOP_EQ)
		{
			df->str_code = sift_scope_dict_find(&sc->meta, pr->vals[0].v.s, (uint32) pr->vals[0].len);
			df->str_missing = df->str_code < 0;
		}
		else if (pr->op == SIFT_COLOP_IN)
		{
			df->nset = pr->nvals;
			df->set_codes = palloc(Max(pr->nvals, 1) * sizeof(int64));
			df->set_missing = palloc0(Max(pr->nvals, 1) * sizeof(bool));
			for (int k = 0; k < pr->nvals; k++)
			{
				df->set_codes[k] = sift_scope_dict_find(&sc->meta, pr->vals[k].v.s, (uint32) pr->vals[k].len);
				df->set_missing[k] = df->set_codes[k] < 0;
			}
		}
	}
}

static bool
dim_filters_match(const TwoScopePlan *tp, const int64 *keys, const int *dim_slot, bool *inexact)
{
	for (int f = 0; f < tp->ndflt; f++)
	{
		const DimFilter *df = &tp->dflt[f];
		const SiftColPred *pr = &tp->preds[df->pred_idx];
		const int64 v = keys[dim_slot[df->dim]];

		if (df->is_str)
		{
			if (pr->op == SIFT_COLOP_ISNULL)
			{
				if (v != SIFT_SCOPE_DIM_DICT_NULL)
					return false;
				continue;
			}
			if (pr->op == SIFT_COLOP_NOTNULL)
			{
				if (v == SIFT_SCOPE_DIM_DICT_NULL)
					return false;
				continue;
			}
			if (v == SIFT_SCOPE_DIM_DICT_NULL)
				return false;
			if (pr->op == SIFT_COLOP_EQ)
			{
				if (v == SIFT_SCOPE_DIM_DICT_UNSEEN && df->str_missing)
					return !(*inexact = true);
				if (df->str_missing || v != df->str_code)
					return false;
			}
			else
			{
				bool		hit = false;

				for (int k = 0; k < df->nset && !hit; k++)
				{
					if (v == SIFT_SCOPE_DIM_DICT_UNSEEN && df->set_missing[k])
						return !(*inexact = true);
					if (!df->set_missing[k] && v == df->set_codes[k])
						hit = true;
				}
				if (!hit)
					return false;
			}
		}
		else
		{
			if (pr->op == SIFT_COLOP_ISNULL)
			{
				if (v != SIFT_SCOPE_DIM_NULL)
					return false;
				continue;
			}
			if (pr->op == SIFT_COLOP_NOTNULL)
			{
				if (v == SIFT_SCOPE_DIM_NULL)
					return false;
				continue;
			}
			if (v == SIFT_SCOPE_DIM_NULL)
				return false;
			switch (pr->op)
			{
				case SIFT_COLOP_EQ: if (v != pr->vals[0].v.i) return false; break;
				case SIFT_COLOP_LT: if (v >= pr->vals[0].v.i) return false; break;
				case SIFT_COLOP_LE: if (v > pr->vals[0].v.i) return false; break;
				case SIFT_COLOP_GT: if (v <= pr->vals[0].v.i) return false; break;
				case SIFT_COLOP_GE: if (v < pr->vals[0].v.i) return false; break;
				case SIFT_COLOP_IN:
					{
						bool		hit = false;

						for (int k = 0; k < pr->nvals && !hit; k++)
							hit = v == pr->vals[k].v.i;
						if (!hit)
							return false;
					}
					break;
				default:
					return false;
			}
		}
	}
	return true;
}

bool
two_scope_rdim_bounds_of(const SiftStarDim *dim, uint32 r, int64 *lo_out, int64 *hi_out)
{
	int64		lo = dim->rng_lo[r];
	int64		hi = dim->rng_hi[r];

	if (!dim->shape.lo_inc)
	{
		if (lo == PG_INT64_MAX)
			return false;
		lo++;
	}
	if (!dim->shape.hi_inc)
	{
		if (hi == PG_INT64_MIN)
			return false;
		hi--;
	}
	*lo_out = lo;
	*hi_out = hi;
	return lo <= hi;
}

static SiftScopeMonthWindow
window_from_days(const DaySpan *s, int64 unit)
{
	SiftScopeMonthWindow w = {0};
	const int64 lo = s->lo == PG_INT64_MIN ? PG_INT64_MIN : sift_scope_scale_time(s->lo, unit);
	const bool	hi_max = s->hi == PG_INT64_MAX || s->hi >= PG_INT64_MAX / unit - 1;
	const int64 hi = hi_max ? PG_INT64_MAX : sift_scope_scale_time(s->hi + 1, unit);

	w.ranged = lo > PG_INT64_MIN || !hi_max;
	if (!w.ranged)
		return w;
	w.has_lo = lo > PG_INT64_MIN;
	w.hi_max = hi_max;
	w.lo = lo;
	w.hi = hi;
	w.first = w.has_lo ? sift_scope_month_of(lo) : PG_INT32_MIN;
	w.last = !w.hi_max ? sift_scope_month_of(hi - 1) : PG_INT32_MAX;
	w.empty = !w.hi_max && w.lo >= w.hi;
	return w;
}

static bool
cube_slots_exact(const TwoScopePlan *tp, const SiftScopeCubeAcc *c)
{
	const SiftScopeListMeasure *lm = tp->lm;

	if ((uint32) lm->avg_slot >= c->shape.nmeas || (c->leaf[lm->avg_slot].zflags & SIFT_SLA_SKIP))
		return false;
	if (((tp->list_need_mask >> lm->cnt_slot) & 1) &&
		((uint32) lm->cnt_slot >= c->shape.nmeas || (c->leaf[lm->cnt_slot].zflags & SIFT_SLA_SKIP)))
		return false;
	for (int e = 0; e < lm->nenums; e++)
		if (((tp->used_enum_mask >> e) & 1) &&
			((uint32) lm->enums[e].slot >= c->shape.nmeas || (c->leaf[lm->enums[e].slot].zflags & SIFT_SLA_SKIP)))
			return false;
	return true;
}

static bool
select_dim_level(uint32 dim_mask, const SiftScopeCubeAcc *c, const SiftScopeDim **sd_out,
				 uint32 *nk_out, uint8 rdims[SIFT_SCOPE_RDIMS_CAP], int dim_slot[SIFT_SCOPE_DIMS_CAP])
{
	const SiftScopeDim *sd = NULL;
	uint32		nk = 0;

	for (int d = 0; d < SIFT_SCOPE_DIMS_CAP; d++)
		dim_slot[d] = -1;
	if (pg_popcount32(dim_mask) == 1)
	{
		const int	d = pg_rightmost_one_pos32(dim_mask);

		if ((uint32) d >= c->shape.ndims)
			return false;
		sd = &c->dim[d];
		nk = 1;
		rdims[0] = (uint8) d;
	}
	else
	{
		int			best = -1;
		uint8		best_nk = UINT8_MAX;

		for (uint8 r = 0; r < c->shape.nrollups; r++)
		{
			uint32		rm = 0;

			for (uint8 i = 0; i < c->shape.rollup[r].nd; i++)
				rm |= UINT32_C(1) << c->shape.rollup[r].dim[i];
			if ((dim_mask & ~rm) == 0 && c->shape.rollup[r].nd < best_nk && !c->rollup[r].overflow)
			{
				best = (int) r;
				best_nk = c->shape.rollup[r].nd;
			}
		}
		if (best < 0 || (uint32) best >= c->shape.nrollups)
			return false;
		sd = &c->rollup[best];
		nk = sd->nk;
		for (uint32 i = 0; i < nk; i++)
			rdims[i] = c->shape.rollup[best].dim[i];
	}
	if (sd->overflow)
		return false;
	for (uint32 i = 0; i < nk; i++)
		dim_slot[rdims[i]] = (int) i;
	*sd_out = sd;
	*nk_out = nk;
	return true;
}

static bool
month_bounds_for_ent_month(const DaySpan *spans, int nspans, int32 *mo_lo, int32 *mo_hi)
{
	if (nspans == 1 && spans[0].lo == PG_INT64_MIN && spans[0].hi == PG_INT64_MAX)
	{
		*mo_lo = *mo_hi = SIFT_SCOPE_NO_MONTH;
		return true;
	}
	if (nspans != 1 || spans[0].lo == PG_INT64_MIN || spans[0].hi == PG_INT64_MAX)
		return false;
	{
		const int64 u = USECS_PER_DAY;
		const int64 t_lo = sift_scope_scale_time(spans[0].lo, u);
		const int64 t_hi = sift_scope_scale_time(spans[0].hi + 1, u);
		const int32 m_lo = sift_scope_month_of(t_lo);
		const int32 m_hi = sift_scope_month_of(t_hi - 1);

		if (t_lo != sift_scope_month_first(m_lo) || !sift_scope_ends_by(sift_scope_month_end(m_hi), t_hi))
			return false;
		*mo_lo = m_lo;
		*mo_hi = m_hi;
		return true;
	}
}

static uint32
hash_out_dim_keys(const TwoScopePlan *tp, const int *used_dims, int n_used_dims,
				  const int64 *keys, const int *dim_slot, uint32 ht_cap)
{
	uint32		h = 0;

	for (int ui = 0; ui < n_used_dims; ui++)
	{
		const int	d = used_dims[ui];
		bool		keep = false;

		for (int k = 0; k < tp->outer_spec->nkeys && !keep; k++)
			keep |= tp->kbind[k].dim == d;
		for (int k = 0; k < tp->ext->n_spine_keys && !keep; k++)
			keep |= tp->skbind[k].dim == d;
		if (keep)
			h = (uint32) sift_fold64(h, sift_fmix64((uint64) keys[dim_slot[d]] ^ ((uint64) ui << 48)));
	}
	return h & (ht_cap - 1);
}

static bool
out_dim_keys_eq(const TwoScopePlan *tp, const TwoEmitGroup *cand, const int64 *keys, const int *dim_slot)
{
	for (int k = 0; k < tp->outer_spec->nkeys; k++)
	{
		const int	d = tp->kbind[k].dim;

		if (d >= 0 && cand->dim_keys[d] != keys[dim_slot[d]])
			return false;
	}
	for (int k = 0; k < tp->ext->n_spine_keys; k++)
	{
		const int	d = tp->skbind[k].dim;

		if (d >= 0 && cand->dim_keys[d] != keys[dim_slot[d]])
			return false;
	}
	return true;
}

typedef struct DistBucketAccum
{
	uint32	   *ids;
	uint32		n;
	uint32		cap;
	int32		last_ei;
} DistBucketAccum;

static void
dist_bucket_push(DistBucketAccum *b, int32 ei, uint32 ent_id)
{
	if (b->last_ei == ei + 1)
		return;
	b->last_ei = ei + 1;
	if (b->n == b->cap)
	{
		const Size	max_cap = MaxAllocSize / sizeof(uint32);
		uint32		next_cap;
		Size		bytes;
		uint32	   *next_ids;

		if ((Size) b->cap >= max_cap)
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("distinct entity bucket exceeds MaxAllocSize")));
		next_cap = b->cap == 0 ? 16 : (uint32) Min((Size) b->cap * 2, max_cap);
		bytes = (Size) next_cap * sizeof(uint32);
		next_ids = b->ids ? repalloc(b->ids, bytes) : palloc(bytes);
		b->ids = next_ids;
		b->cap = next_cap;
	}
	b->ids[b->n++] = ent_id;
}

static bool
collect_dim_groups(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeCubeAcc *c,
				   const DaySpan *spans, int nspans, bool has_period, uint32 period_row,
				   bool has_month, int32 month_bucket, TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io)
{
	const SiftScopeListMeasure *lm = tp->lm;
	const SiftScopeDim *sd = NULL;
	uint8		rdims[SIFT_SCOPE_RDIMS_CAP];
	int			dim_slot[SIFT_SCOPE_DIMS_CAP];
	uint32		nk = 0;
	Size		rsz;
	uint32		first_idx = *nout_io;
	uint32		ht_cap = 16;
	uint32	   *ht = NULL;
	int			used_dims[SIFT_SCOPE_DIMS_CAP];
	int			n_used_dims = 0;
	DistBucketAccum *dacc = NULL;

	if (!select_dim_level(tp->dim_mask, c, &sd, &nk, rdims, dim_slot))
		return false;
	if (tp->need_bins && (!c->shape.dim_bins || !((c->shape.bin_meas >> lm->avg_slot) & 1) ||
						  !(c->leaf[lm->avg_slot].zflags & SIFT_SLA_BINS)))
		return false;
	for (int d = 0; d < SIFT_SCOPE_DIMS_CAP; d++)
		if (((tp->dim_mask >> d) & 1) && n_used_dims < lengthof(used_dims))
			used_dims[n_used_dims++] = d;
	while (ht_cap < sd->ngroups * 2)
		ht_cap *= 2;
	ht = palloc0(ht_cap * sizeof(uint32));
	rsz = sift_rec_size(&c->shape, nk);
	for (uint32 i = 0; i < sd->ngroups; i++)
	{
		const char *rec = sd->groups + (Size) i * rsz;
		const int64 *keys = (const int64 *) rec;
		const uint64 cnt = *(const uint64 *) (rec + (Size) nk * sizeof(int64));
		const SiftScopeGroupM *gm = (const SiftScopeGroupM *) (rec + (Size) (nk + 1) * sizeof(int64));
		const SiftScopeGroupExt *ge = c->shape.minmax ?
			(const SiftScopeGroupExt *) ((const char *) gm + (Size) c->shape.nmeas * sizeof(SiftScopeGroupM)) : NULL;
		const SiftScopeGroupBins *gb = c->shape.dim_bins ? sift_rec_bins(&c->shape, (char *) rec, nk) : NULL;
		bool		inexact = false;
		uint32		h;
		TwoEmitGroup *g = NULL;

		CHECK_FOR_INTERRUPTS();
		if (cnt == 0 || gm[lm->avg_slot].nn == 0)
			continue;
		for (int k = 0; k < tp->outer_spec->nkeys; k++)
			if (tp->kbind[k].dim >= 0 && tp->kbind[k].is_str &&
				keys[dim_slot[tp->kbind[k].dim]] == SIFT_SCOPE_DIM_DICT_UNSEEN)
				return false;
		for (int k = 0; k < tp->ext->n_spine_keys; k++)
			if (tp->skbind[k].dim >= 0 && tp->skbind[k].is_str &&
				keys[dim_slot[tp->skbind[k].dim]] == SIFT_SCOPE_DIM_DICT_UNSEEN)
				return false;
		if (!dim_filters_match(tp, keys, dim_slot, &inexact))
		{
			if (inexact)
				return false;
			continue;
		}
		h = hash_out_dim_keys(tp, used_dims, n_used_dims, keys, dim_slot, ht_cap);
		while (ht[h] != 0)
		{
			TwoEmitGroup *cand = &(*out_io)[first_idx + ht[h] - 1];

			if (out_dim_keys_eq(tp, cand, keys, dim_slot))
			{
				g = cand;
				break;
			}
			h = (h + 1) & (ht_cap - 1);
		}
		if (g == NULL)
		{
			if (*nout_io == *cap_io)
			{
				*cap_io = *cap_io == 0 ? 16 : *cap_io * 2;
				*out_io = *out_io ? repalloc(*out_io, *cap_io * sizeof(TwoEmitGroup)) :
					palloc(*cap_io * sizeof(TwoEmitGroup));
			}
			g = &(*out_io)[(*nout_io)++];
			memset(g, 0, sizeof(*g));
			g->has_period = has_period;
			g->period_row = period_row;
			g->has_month = has_month;
			g->month_bucket = month_bucket;
			g->has_dim_keys = true;
			for (int d = 0; d < SIFT_SCOPE_DIMS_CAP; d++)
				if (dim_slot[d] >= 0)
					g->dim_keys[d] = keys[dim_slot[d]];
			ht[h] = (*nout_io) - first_idx;
		}
		g->cnt += gm[lm->avg_slot].nn;
		g->avg_leaf.sum_f += gm[lm->avg_slot].sum_f;
		if ((tp->list_need_mask >> lm->cnt_slot) & 1)
			g->cnt_leaf.sum += gm[lm->cnt_slot].sum;
		for (int e = 0; e < lm->nenums; e++)
			if ((tp->used_enum_mask >> e) & 1)
				g->enum_leaf[e].sum += gm[lm->enums[e].slot].sum;
		if (tp->need_bins)
		{
			const SiftScopeGroupBins *eb = &gb[sift_shape_bin_ord(&c->shape, lm->avg_slot)];

			g->has_bins = true;
			for (int b = 0; b < 5; b++)
				g->avg_bins.bin_n[b] += eb->bin_n[b];
		}
		if (tp->need_minmax && ge != NULL)
		{
			const SiftScopeGroupExt *ex = &ge[lm->avg_slot];

			if (!g->has_minmax)
			{
				g->min_bits = ex->min;
				g->max_bits = ex->max;
				g->has_minmax = true;
			}
			else
			{
				double		mn,
							mx,
							cmn,
							cmx;

				memcpy(&mn, &ex->min, sizeof(mn));
				memcpy(&mx, &ex->max, sizeof(mx));
				memcpy(&cmn, &g->min_bits, sizeof(cmn));
				memcpy(&cmx, &g->max_bits, sizeof(cmx));
				if (sift_f8_cmp(mn, cmn) < 0)
					g->min_bits = ex->min;
				if (sift_f8_cmp(mx, cmx) > 0)
					g->max_bits = ex->max;
			}
		}
	}
	if (!tp->need_dist_ent || *nout_io == first_idx)
		return true;

	{
		const SiftF2ScopeParts *p = (const SiftF2ScopeParts *) sc->entity.arg;
		int32		mo_lo = 0,
					mo_hi = 0;
		const uint32 *ids;
		uint32		nent = 0;
		const uint32 nb = *nout_io - first_idx;

		if (sc->nchanged > 0 || !(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) ||
			sc->meta.entity_month.len == 0 || p->any_dirty || p->added != NULL ||
			c->shape.ndsets == 0 || c->dset[0] == NULL || c->dset[0]->overflow ||
			c->dset[0]->n > DIST_FALLBACK_MAX_MEMBERS ||
			!month_bounds_for_ent_month(spans, nspans, &mo_lo, &mo_hi))
			return false;
		dacc = palloc0(nb * sizeof(DistBucketAccum));
		ids = sift_scube_dset_ids(c, 0, &nent);
		for (uint32 ei = 0; ei < nent; ei++)
		{
			SiftScopeCubeAcc ec;
			const SiftScopeDim *esd = NULL;
			uint8		erdims[SIFT_SCOPE_RDIMS_CAP];
			int			edim_slot[SIFT_SCOPE_DIMS_CAP];
			uint32		enk = 0;
			Size		ersz;

			CHECK_FOR_INTERRUPTS();
			if (!sift_scope_entity_month_cube(&sc->meta, (int64) ids[ei], mo_lo, mo_hi, true,
											  tp->excl_col == 0, c->shape, &ec))
				continue;
			if (!select_dim_level(tp->dim_mask, &ec, &esd, &enk, erdims, edim_slot) ||
				(ec.leaf[lm->avg_slot].zflags & SIFT_SLA_SKIP))
			{
				sift_scube_free(&ec);
				return false;
			}
			ersz = sift_rec_size(&ec.shape, enk);
			for (uint32 i = 0; i < esd->ngroups; i++)
			{
				const char *rec = esd->groups + (Size) i * ersz;
				const int64 *ekeys = (const int64 *) rec;
				const uint64 ecnt = *(const uint64 *) (rec + (Size) enk * sizeof(int64));
				const SiftScopeGroupM *egm = (const SiftScopeGroupM *) (rec + (Size) (enk + 1) * sizeof(int64));
				bool		inexact = false;
				uint32		h;
				uint32		bi = UINT32_MAX;

				if (ecnt == 0 || egm[lm->avg_slot].nn == 0)
					continue;
				if (!dim_filters_match(tp, ekeys, edim_slot, &inexact))
				{
					if (inexact)
					{
						sift_scube_free(&ec);
						return false;
					}
					continue;
				}
				h = hash_out_dim_keys(tp, used_dims, n_used_dims, ekeys, edim_slot, ht_cap);
				while (ht[h] != 0)
				{
					if (out_dim_keys_eq(tp, &(*out_io)[first_idx + ht[h] - 1], ekeys, edim_slot))
					{
						bi = ht[h] - 1;
						break;
					}
					h = (h + 1) & (ht_cap - 1);
				}
				if (bi != UINT32_MAX)
					dist_bucket_push(&dacc[bi], (int32) ei, ids[ei]);
			}
			sift_scube_free(&ec);
		}
		for (uint32 bi = 0; bi < nb; bi++)
		{
			(*out_io)[first_idx + bi].has_eids = true;
			(*out_io)[first_idx + bi].eids = dacc[bi].ids;
			(*out_io)[first_idx + bi].neids = dacc[bi].n;
		}
	}
	return true;
}

static bool
collect_flat_group(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeCubeAcc *c,
				   const DaySpan *spans, int nspans, bool has_period, uint32 period_row,
				   bool has_month, int32 month_bucket, TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io)
{
	const SiftScopeListMeasure *lm = tp->lm;
	const uint64 nn = c->row_count > c->leaf[lm->avg_slot].nnull ? c->row_count - c->leaf[lm->avg_slot].nnull : 0;
	TwoEmitGroup *g;

	if (nn == 0)
		return true;
	if (tp->need_bins && (!((c->shape.bin_meas >> lm->avg_slot) & 1) || !(c->leaf[lm->avg_slot].zflags & SIFT_SLA_BINS)))
		return false;
	if (*nout_io == *cap_io)
	{
		*cap_io = *cap_io == 0 ? 16 : *cap_io * 2;
		*out_io = *out_io ? repalloc(*out_io, *cap_io * sizeof(TwoEmitGroup)) : palloc(*cap_io * sizeof(TwoEmitGroup));
	}
	g = &(*out_io)[(*nout_io)++];
	memset(g, 0, sizeof(*g));
	g->has_period = has_period;
	g->period_row = period_row;
	g->has_month = has_month;
	g->month_bucket = month_bucket;
	g->cnt = nn;
	g->avg_leaf = c->leaf[lm->avg_slot];
	if ((tp->list_need_mask >> lm->cnt_slot) & 1)
		g->cnt_leaf = c->leaf[lm->cnt_slot];
	for (int e = 0; e < lm->nenums; e++)
		if ((tp->used_enum_mask >> e) & 1)
			g->enum_leaf[e] = c->leaf[lm->enums[e].slot];
	if (tp->need_bins)
	{
		g->has_bins = true;
		memcpy(g->avg_bins.bin_n, g->avg_leaf.bin_n, sizeof(g->avg_bins.bin_n));
	}
	if (tp->need_minmax)
	{
		g->has_minmax = true;
		g->min_bits = g->avg_leaf.min;
		g->max_bits = g->avg_leaf.max;
	}
	if (tp->need_dist_ent)
	{
		if (c->leaf[lm->avg_slot].nnull == 0 && c->shape.ndsets >= 1 &&
			(c->dset[0] == NULL || !c->dset[0]->overflow))
		{
			uint32		n = 0;
			const uint32 *ids = sift_scube_dset_ids(c, 0, &n);

			g->has_eids = true;
			g->neids = n;
			g->eids = n > 0 ? memcpy(palloc(n * sizeof(uint32)), ids, n * sizeof(uint32)) : NULL;
		}
		else if (c->shape.ndsets >= 2 && sc->dset_filter_meas == lm->avg_slot &&
				 (c->dset[1] == NULL || !c->dset[1]->overflow))
		{
			uint32		n = 0;
			const uint32 *ids = sift_scube_dset_ids(c, 1, &n);

			g->has_eids = true;
			g->neids = n;
			g->eids = n > 0 ? memcpy(palloc(n * sizeof(uint32)), ids, n * sizeof(uint32)) : NULL;
		}
		else
		{
			const SiftF2ScopeParts *p = (const SiftF2ScopeParts *) sc->entity.arg;
			int32		mo_lo = 0,
						mo_hi = 0;
			const uint32 *ids;
			uint32		n0 = 0;

			if (sc->nchanged > 0 || !(sc->meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) ||
				sc->meta.entity_month.len == 0 || p->any_dirty || p->added != NULL ||
				c->shape.ndsets == 0 || c->dset[0] == NULL || c->dset[0]->overflow ||
				c->dset[0]->n > DIST_FALLBACK_MAX_MEMBERS ||
				!month_bounds_for_ent_month(spans, nspans, &mo_lo, &mo_hi))
				return false;
			ids = sift_scube_dset_ids(c, 0, &n0);
			g->has_eids = true;
			g->eids = n0 > 0 ? palloc(n0 * sizeof(uint32)) : NULL;
			for (uint32 ei = 0; ei < n0; ei++)
			{
				SiftScopeCubeAcc ec;

				CHECK_FOR_INTERRUPTS();
				if (!sift_scope_entity_month_cube(&sc->meta, (int64) ids[ei], mo_lo, mo_hi, true,
												  tp->excl_col == 0, c->shape, &ec))
					continue;
				if (ec.leaf[lm->avg_slot].zflags & SIFT_SLA_SKIP)
				{
					sift_scube_free(&ec);
					return false;
				}
				if (ec.row_count > ec.leaf[lm->avg_slot].nnull)
					g->eids[g->neids++] = ids[ei];
				sift_scube_free(&ec);
			}
		}
	}
	return true;
}

bool
two_scope_collect_span_cube(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
							const SiftScopeQueryNeeds *q, const DaySpan *spans, int nspans,
							bool has_period, uint32 period_row, bool has_month, int32 month_bucket,
							TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io)
{
	SiftScopeCubeAcc acc = {0};
	bool		have = false;

	for (int si = 0; si < nspans; si++)
	{
		SiftScopeMonthWindow w = tp->cfg.time_leaf >= 0 ?
			window_from_days(&spans[si], tp->cfg.time_unit) : (SiftScopeMonthWindow) {0};
		SiftScopeCubeAcc c;
		bool		inexact = false;
		bool		has;

		if (w.empty)
			continue;
		if (w.ranged && w.has_lo && !w.hi_max && (int64) w.last - w.first >= 600)
		{
			if (have)
				sift_scube_free(&acc);
			return false;
		}
		has = sift_f2_scope_read_cube(sc, root, key, *q, &w, &c, &inexact);
		if (inexact)
		{
			if (has)
				sift_scube_free(&c);
			if (have)
				sift_scube_free(&acc);
			return false;
		}
		if (!has)
			continue;
		if (!cube_slots_exact(tp, &c))
		{
			sift_scube_free(&c);
			if (have)
				sift_scube_free(&acc);
			return false;
		}
		if (!have)
		{
			acc = c;
			have = true;
		}
		else
		{
			sift_scube_merge(&acc, &c, NULL);
			sift_scube_free(&c);
		}
	}
	if (!have)
		return true;
	{
		const bool	ok = tp->dim_mask != 0
			? collect_dim_groups(tp, sc, &acc, spans, nspans, has_period, period_row, has_month, month_bucket, out_io, nout_io, cap_io)
			: collect_flat_group(tp, sc, &acc, spans, nspans, has_period, period_row, has_month, month_bucket, out_io, nout_io, cap_io);

		sift_scube_free(&acc);
		return ok;
	}
}

bool
two_scope_collect_months_for_spans(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
								   const SiftScopeQueryNeeds *q, const DaySpan *spans, int nspans,
								   bool has_period, uint32 period_row,
								   TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io)
{
	int32	   *months = NULL;
	uint32		nm;
	bool		inexact = false;
	const SiftScopeMonthWindow all_w = {0};

	nm = sift_f2_scope_key_months(sc, root, key, q, &all_w, &months, &inexact);
	if (inexact)
	{
		if (months != NULL)
			pfree(months);
		return false;
	}
	for (uint32 i = 0; i < nm; i++)
	{
		const int32 m = months[i];
		DaySpan		ms = {(int64) sift_pag_month_first_day(m), (int64) sift_pag_month_first_day(m + 1) - 1};
		DaySpan		isect[SIFT_PREAGG_VQUAL_MAX_SPANS];
		int			ni;
		bool		ok = false;

		if (ms.lo < SIFT_PAG_MONTH_DAY_MIN || ms.hi > SIFT_PAG_MONTH_DAY_MAX)
		{
			pfree(months);
			return false;
		}
		(void) sift_agg_preagg_month_start_date(m, &ok);
		if (!ok)
		{
			pfree(months);
			return false;
		}
		ni = two_scope_intersect_day_spans(spans, nspans, &ms, 1, isect);
		if (ni < 0 || !two_scope_collect_span_cube(tp, sc, root, key, q, isect, ni, has_period, period_row, true, m, out_io, nout_io, cap_io))
		{
			pfree(months);
			return false;
		}
	}
	if (months != NULL)
		pfree(months);
	return true;
}
