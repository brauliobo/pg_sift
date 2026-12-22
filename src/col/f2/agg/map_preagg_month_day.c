#include "postgres.h"

#include "access/relation.h"
#include "nodes/pathnodes.h"
#include "utils/rel.h"

#include "col/f2/agg/map_preagg_month_day.h"

bool
sift_agg_map_month_day_split_ok(const SiftPreaggMonthDaySplit *split)
{
	if (split == NULL)
		return false;
	if (split->nboundary > 0)
	{
		int64		interior_days = (int64) split->interior_hi - (int64) split->interior_lo + 1;
		int64		boundary_days = 0;

		for (int i = 0; i < split->nboundary; i++)
			boundary_days += (int64) split->boundary[i].hi - (int64) split->boundary[i].lo + 1;
		if (interior_days <= boundary_days)
			return false;
	}
	return true;
}

bool
sift_agg_map_split_range_dim(const SiftStarDim *rdim, MapRangeMonthDaySplit *out)
{
	int64		interior_days = 0;
	int64		boundary_days = 0;

	*out = (MapRangeMonthDaySplit) {0};
	if (rdim == NULL || rdim->nrng == 0 || rdim->nrng > MAP_RANGE_MD_PERIODS ||
		!rdim->rng_disjoint || sift_agg_preagg_range_month_aligned(rdim))
		return false;
	for (uint32 r = 0; r < rdim->nrng; r++)
	{
		int64		lo,
					hi;
		SiftPreaggMonthDaySplit ps;

		if (!sift_star_dim_range(rdim, r, &lo, &hi) ||
			lo < SIFT_PAG_MONTH_DAY_MIN || hi > SIFT_PAG_MONTH_DAY_MAX ||
			!sift_agg_preagg_split_month_day((int32) lo, (int32) hi, &ps))
			return false;
		if (ps.has_interior)
		{
			out->interior[out->ninterior++] = (MapRangeSubSpan) {ps.interior_lo, ps.interior_hi, rdim->rng_ord[r]};
			interior_days += (int64) ps.interior_hi - (int64) ps.interior_lo + 1;
		}
		for (int b = 0; b < ps.nboundary; b++)
		{
			if (out->nboundary >= MAP_RANGE_MD_BOUNDARY)
				return false;
			out->boundary[out->nboundary++] = (MapRangeSubSpan) {ps.boundary[b].lo, ps.boundary[b].hi, rdim->rng_ord[r]};
			boundary_days += (int64) ps.boundary[b].hi - (int64) ps.boundary[b].lo + 1;
		}
	}
	return out->ninterior > 0 && out->nboundary > 0 && interior_days > boundary_days;
}

void
sift_agg_map_build_sub_rdim(const SiftStarDim *orig, const MapRangeSubSpan *spans, int nspans,
							SiftStarDim *sub_out, uint32 *ord_buf,
							int64 *lo_buf, int64 *hi_buf, int64 *max_buf)
{
	uint32		sz = 1;

	*sub_out = *orig;
	sub_out->shape.lo_inc = true;
	sub_out->shape.hi_inc = true;
	sub_out->nrng = (uint32) nspans;
	while (sz < sub_out->nrng)
		sz <<= 1;
	sub_out->rng_size = sz;
	sub_out->rng_ord = ord_buf;
	sub_out->rng_lo = lo_buf;
	sub_out->rng_hi = hi_buf;
	sub_out->rng_max = max_buf;
	sub_out->rng_disjoint = true;
	for (uint32 i = 0; i < sz; i++)
		max_buf[sz + i] = i < sub_out->nrng ? (int64) spans[i].hi : PG_INT64_MIN;
	for (int i = 0; i < nspans; i++)
	{
		ord_buf[i] = spans[i].row;
		lo_buf[i] = (int64) spans[i].lo;
		hi_buf[i] = (int64) spans[i].hi;
		if (i > 0 && lo_buf[i] <= hi_buf[i - 1])
			sub_out->rng_disjoint = false;
	}
	for (uint32 i = sz - 1; i > 0; i--)
		max_buf[i] = Max(max_buf[2 * i], max_buf[2 * i + 1]);
	sub_out->hull_min = nspans > 0 ? lo_buf[0] : 0;
	sub_out->hull_max = nspans > 0 ? max_buf[1] : -1;
}

void
sift_agg_map_classify_range_zone(const SiftStarDim *rdim, const MapRangeMonthDaySplit *rsplit,
								 const SiftZone *rz,
								 bool *skip_month, bool *prefer_month, bool *try_combine)
{
	bool		ov_interior = false;
	bool		ov_boundary = false;

	if (rz == NULL)
	{
		*skip_month = true;
		*prefer_month = false;
		*try_combine = true;
		return;
	}
	if (rz->nnull == 0)
	{
		bool		any_ov = false;
		bool		straddle = false;

		for (uint32 r = 0; r < rdim->nrng; r++)
		{
			int64		lo,
						hi;

			if (!sift_star_dim_range(rdim, r, &lo, &hi) || rz->max < lo || rz->min > hi)
				continue;
			any_ov = true;
			if (rz->min < lo || rz->max > hi)
			{
				straddle = true;
				break;
			}
		}
		if (any_ov && !straddle)
		{
			*skip_month = false;
			*prefer_month = true;
			*try_combine = false;
			return;
		}
	}
	for (int i = 0; i < rsplit->ninterior; i++)
		if (rz->max >= rsplit->interior[i].lo && rz->min <= rsplit->interior[i].hi)
		{
			ov_interior = true;
			break;
		}
	for (int i = 0; i < rsplit->nboundary; i++)
		if (rz->max >= rsplit->boundary[i].lo && rz->min <= rsplit->boundary[i].hi)
		{
			ov_boundary = true;
			break;
		}
	*skip_month = ov_boundary;
	*prefer_month = ov_interior && !ov_boundary;
	*try_combine = ov_interior && ov_boundary;
}

bool
sift_agg_map_narrow_range_preds(MemoryContext cx, const SiftF2GranOffer *o,
								SiftColPred *preds, int npred, int range_leaf,
								int64 hull_lo, int64 hull_hi,
								SiftColValue *tmp_lo, SiftColValue *tmp_hi,
								SiftF2GranOffer *sub_o, SiftColPred **orig_preds_out)
{
	SiftColPred *orig_preds = NULL;
	bool	   *sub_decided = NULL;
	bool		rewrote = false;

	*orig_preds_out = NULL;
	if (preds == NULL || npred <= 0)
		return false;
	tmp_lo->v.i = hull_lo;
	tmp_hi->v.i = hull_hi;
	for (int k = 0; k < npred; k++)
	{
		const SiftColPred *p = &preds[k];
		bool		is_lo;

		if (p->col != range_leaf || p->nvals != 1 || p->vals == NULL || !sift_col_pred_is_bound(p))
			continue;
		if (p->op == SIFT_COLOP_GE || p->op == SIFT_COLOP_GT)
		{
			if (p->vals[0].v.i + (p->op == SIFT_COLOP_GT ? 1 : 0) > hull_lo)
				continue;
			is_lo = true;
		}
		else if (p->op == SIFT_COLOP_LE || p->op == SIFT_COLOP_LT)
		{
			if (p->vals[0].v.i - (p->op == SIFT_COLOP_LT ? 1 : 0) < hull_hi)
				continue;
			is_lo = false;
		}
		else
			continue;
		if (!rewrote)
		{
			orig_preds = MemoryContextAlloc(cx, sizeof(SiftColPred) * npred);
			memcpy(orig_preds, preds, sizeof(SiftColPred) * npred);
			if (o->npreds == npred && o->decided != NULL)
			{
				sub_decided = MemoryContextAlloc(cx, sizeof(bool) * npred);
				memcpy(sub_decided, o->decided, sizeof(bool) * npred);
				sub_o->decided = sub_decided;
			}
			sub_o->rows_pass = false;
			rewrote = true;
		}
		preds[k].op = is_lo ? SIFT_COLOP_GE : SIFT_COLOP_LE;
		preds[k].vals = is_lo ? tmp_lo : tmp_hi;
		if (sub_decided != NULL)
			sub_decided[k] = false;
	}
	*orig_preds_out = orig_preds;
	return rewrote;
}

Oid
sift_agg_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel,
							Relation heap, Relation base,
							const SiftAggSpec *spec,
							List *indexes,
							double rows,
							List **veto_io,
							double *cover_share_out)
{
	Relation	base_idx = spec->is_table ? NULL : base;
	double		full_days = 0.0,
				window_days = 0.0,
				span_days = 0.0;
	Oid			month_oid = InvalidOid;
	Oid			day_oid = InvalidOid;
	List	   *kept = NIL;

	if (rows <= 0.0)
		return InvalidOid;
	if (!sift_agg_spec_range_days(root, rel, heap, base_idx, spec, &full_days, &window_days, &span_days) ||
		window_days <= 0.0 || full_days <= 0.0 || full_days >= window_days)
		return InvalidOid;
	if (full_days <= (window_days - full_days))
		return InvalidOid;

	foreach_node(IndexOptInfo, ix, indexes)
	{
		Relation	index;
		const SiftPreaggIndexSpec *def;

		if (OidIsValid(month_oid) && OidIsValid(day_oid))
			break;
		index = index_open(ix->indexoid, AccessShareLock);
		def = sift_agg_derived_preagg_catalog_def(heap, index, base);
		if (def != NULL && def->plan.ncubes > 0 && def->lookup.decl == NULL &&
			def->group_leaf == spec->ext->elem.group_leaf)
		{
			if (!OidIsValid(month_oid) && sift_preagg_plan_is_month_only(def))
				month_oid = ix->indexoid;
			else if (!OidIsValid(day_oid) && !sift_preagg_plan_is_month_only(def))
				day_oid = ix->indexoid;
		}
		index_close(index, AccessShareLock);
	}
	if (!OidIsValid(month_oid) || !OidIsValid(day_oid))
		return InvalidOid;

	if (veto_io != NULL && *veto_io != NIL)
	{
		const char *month_veto = sift_preagg_veto_reason(*veto_io, month_oid);
		const char *day_veto = sift_preagg_veto_reason(*veto_io, day_oid);

		if ((month_veto != NULL && strcmp(month_veto, "cube_cost_exceeds_raw") == 0) ||
			(day_veto != NULL && strcmp(day_veto, "cube_cost_exceeds_raw") == 0))
			return InvalidOid;
		foreach_node(List, entry, *veto_io)
		{
			const Oid	oid = (Oid) intVal(linitial(entry));

			if (oid == month_oid || oid == day_oid)
				continue;
			kept = lappend(kept, entry);
		}
		*veto_io = kept;
	}
	if (cover_share_out != NULL)
		*cover_share_out = full_days / window_days;
	return month_oid;
}
