/*
 * col/f2/agg/preagg_dist.c - 3-tier COUNT(DISTINCT) resolution shared by map_preagg.c and two_preagg.c (col/f2/agg/preagg_dist.h).
 */
/* check-memory: allow-allocs zone tables are bounded by the granules of one part */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/memutils.h"

#include "agg/star/dense.h"
#include "agg/star/int.h"
#include "col/f2/point_dir.h"
#include "col/f2/f2.h"
#include "core/bounds.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/pred/pred.h"

int
sift_agg_preagg_find_dim_kind(const SiftPreaggCubeDesc *cd, int leaf, SiftPreaggDimKind kind)
{
	for (int d = 0; d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf && cd->dim_kind[d] == kind)
			return d;
	return -1;
}

bool
sift_agg_preagg_row_dim_leaf(const SiftF2GranOffer *o, uint16 part_leaf)
{
	for (int c = 0; c < o->schema->ncols; c++)
	{
		const SiftColDef *d = &o->schema->cols[c];

		if (d->parent < 0 && d->lane == 0 && d->kind == SIFT_COLK_SCALAR && !sift_col_def_is_wide(d) &&
			sift_f2_offer_leaf(o, c) == part_leaf)
			return true;
	}
	return false;
}

bool
sift_agg_preagg_zone_const_col_ok(const SiftF2GranOffer *o, int raw_leaf, int phys_leaf)
{
	const SiftColDef *d;

	if (raw_leaf < 0 || phys_leaf < 0)
		return false;
	d = &o->schema->cols[raw_leaf];
	return d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) &&
		!(d->flags & SIFT_COLD_LOSSY) && (d->path == NULL || d->path[0] == '\0') &&
		d->store == SIFT_COLS_INT;
}

bool
sift_agg_preagg_zone_const_part_ok(const SiftF2GranOffer *o, int raw_leaf, int phys_leaf)
{
	const uint32 ng = o->part->hdr.ngranules;
	const uint32 check_ng = ng > 1 ? ng - 1 : ng;
	const SiftZone *zones;
	bool		ok = false;

	if (o->gd == NULL || ng == 0 || !sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf))
		return false;
	zones = sift_agg_preagg_read_zones(o, CurrentMemoryContext, phys_leaf);
	if (zones == NULL)
		return false;
	for (uint32 g = 0; g < check_ng; g++)
	{
		const SiftZone *z = &zones[g];

		if ((z->flags & SIFT_ZONE_NONE) ||
			(z->nnull == 0 && sift_zone_has_int_range(z) && z->min == z->max))
		{
			ok = true;
			break;
		}
	}
	return ok;
}

bool
sift_agg_preagg_bind_dist_attr(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							   int raw_leaf, int phys_leaf, bool is_str,
							   bool col_zone_ok, bool allow_list,
							   SiftKeyDict *ddict, uint8 *mode_out, int *idx_out)
{
	const int	dim = sift_agg_preagg_find_dim_kind(cd, phys_leaf, is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64);
	int			d;

	if (dim >= 0)
	{
		*mode_out = DIST_SRC_DIM;
		*idx_out = dim;
		return true;
	}
	if (allow_list && (d = sift_agg_preagg_find_dist(cd, phys_leaf)) >= 0 &&
		sift_agg_preagg_dist_dict(o, phys_leaf, is_str ? SIFT_PDIM_DICT32 : SIFT_PDIM_INT64, &ddict[d]))
	{
		*mode_out = DIST_SRC_LIST;
		*idx_out = d;
		return true;
	}
	if (!is_str && col_zone_ok && sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf))
	{
		*mode_out = DIST_SRC_ZONE_CONST;
		*idx_out = phys_leaf;
		return true;
	}
	return false;
}

int
sift_agg_preagg_dist_score(const uint8 *dist_mode, int naggs)
{
	int			score = 0;

	for (int j = 0; j < naggs; j++)
	{
		if (dist_mode[j] == DIST_SRC_LIST)
			score += 10;
		else if (dist_mode[j] == DIST_SRC_ZONE_CONST)
			score += 20;
	}
	return score;
}

const SiftZone *
sift_agg_preagg_read_zones(const SiftF2GranOffer *o, MemoryContext pcx, int phys)
{
	sift_phase_visit(sift_resource_id(col_journal_lookup_mvcc, preagg_read_zones_visits, count));
	SiftPart   *part = unconstify(SiftPart *, o->part);
	const SiftSecDirEntry *zs = sift_part_section(part, SEC_ZONES);
	const uint32 ng = part->hdr.ngranules;
	SiftZone   *z;
	MemoryContext cx;

	(void) pcx;
	if (zs == NULL || phys < 0 || phys >= part->hdr.ncols ||
		zs->len != (uint64) part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	if (part->zone_cache != NULL && part->zone_cache[phys] != NULL)
		return (const SiftZone *) part->zone_cache[phys];
	cx = GetMemoryChunkContext(part);
	if (part->zone_cache == NULL)
		part->zone_cache = MemoryContextAllocZero(cx, part->hdr.ncols * sizeof(*part->zone_cache));
	z = MemoryContextAlloc(cx, ng * sizeof(SiftZone));
	sift_part_read_section_bytes(o->rel, part, zs, (uint64) phys * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), z);
	part->zone_cache[phys] = z;
	return z;
}

bool
sift_agg_preagg_dist3_cells_ok(const SiftF2GranOffer *o, MemoryContext pcx,
							   const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
							   const uint32 *cells, uint32 ncells,
							   int naggs, const uint8 *dist_mode, const int *dist,
							   const bool *dist_str, const uint8 *bin_mask,
							   const SiftPreaggPredBind *pbind,
							   const SiftZone **dist_zones, bool *dist_zones_done)
{
	int			ld_s[32];
	bool		ls_s[32];
	uint8		lb_s[32];
	int		   *ld = NULL;
	bool	   *ls = NULL;
	uint8	   *lb = NULL;
	int			nl = 0;
	bool		ok = true;

	for (int j = 0; j < naggs; j++)
	{
		if (dist_mode[j] == DIST_SRC_NONE || dist_mode[j] == DIST_SRC_DIM)
			continue;
		if (dist_mode[j] == DIST_SRC_ZONE_CONST)
		{
			const SiftZone *z;

			if (o->gd == NULL)
				return false;

			if (!dist_zones_done[j])
			{
				dist_zones[j] = sift_agg_preagg_read_zones(o, pcx, dist[j]);
				dist_zones_done[j] = true;
			}
			if (dist_zones[j] == NULL || sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, dist[j]))
			{
				ok = false;
				break;
			}
			z = &dist_zones[j][o->g];
			if (z->nnull != o->gd->nrows && (z->nnull != 0 || !sift_zone_has_int_range(z) || z->min != z->max))
			{
				ok = false;
				break;
			}
		}
		else
		{
			if (ld == NULL)
			{
				if (naggs <= 32)
				{
					ld = ld_s;
					ls = ls_s;
					lb = bin_mask != NULL ? lb_s : NULL;
				}
				else
				{
					ld = palloc(naggs * sizeof(int));
					ls = palloc(naggs * sizeof(bool));
					if (bin_mask != NULL)
						lb = palloc(naggs);
				}
			}
			ld[nl] = dist[j];
			ls[nl] = dist_str[j];
			if (lb != NULL)
				lb[nl] = bin_mask[j];
			nl++;
		}
	}
	if (ok && nl > 0)
		ok = sift_agg_preagg_dist_cells_ok(cd, gran, cells, ncells, nl, ld, ls, lb);
	if (ld != NULL && ld != ld_s)
	{
		pfree(ld);
		pfree(ls);
		if (lb != NULL)
			pfree(lb);
	}
	return ok;
}

bool
sift_agg_preagg_dist3_gran_ok(const SiftF2GranOffer *o, MemoryContext pcx,
							  const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
							  int naggs, const uint8 *dist_mode, const int *dist,
							  const bool *dist_str, const uint8 *bin_mask,
							  const SiftPreaggPredBind *pbind,
							  const SiftZone **dist_zones, bool *dist_zones_done)
{
	return sift_agg_preagg_dist3_cells_ok(o, pcx, cd, gran, NULL, gran->ncells,
										  naggs, dist_mode, dist, dist_str, bin_mask,
										  pbind, dist_zones, dist_zones_done);
}

bool
sift_agg_preagg_elem_bind_init(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
							   const struct SiftStarDim *rdim, int range_leaf, int npred)
{
	*eb = (SiftPreaggElemBind) {.vq_month_dim = -1,.range_month_dim = -1,.month_key_dim = -1};
	eb->pred_dim = palloc(Max(npred, 1) * sizeof(int));
	eb->vq = sift_agg_preagg_vqual_compile(spec, o);
	if (eb->vq == NULL)
		return false;
	if (eb->vq->nexcl > 0)
		eb->excl_psets = sift_f2_pred_sets_new(CurrentMemoryContext, eb->vq->nexcl);
	if (rdim != NULL && !eb->vq->always_true)
	{
		const int	rphys = sift_f2_offer_leaf(o, range_leaf);

		eb->vq_implied = rphys >= 0 && sift_agg_preagg_vqual_implied(eb->vq, rdim, rphys);
	}
	return true;
}

int32
sift_agg_preagg_cell_month(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim)
{
	const int64 key = grp->keys[dim];

	if (cd->dim_kind[dim] == SIFT_PDIM_MONTH)
		return (int32) key;
	if (cd->dim_kind[dim] == SIFT_PDIM_INT64)
		return sift_pag_date_month((int32) key);
	return sift_pag_date_month((int32) sift_pag_floor_div(key, SIFT_PAG_DAY_US));
}

bool
sift_agg_preagg_cal_value(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim,
						  int64 stride, Oid typid, bool date_source, bool check_tz, int64 *out)
{
	const SiftPreaggDimKind kind = cd->dim_kind[dim];
	int64		ts,
				trunc_ts;

	if (stride == 0)
		stride = SIFT_DATEBIN_MONTH;
	if (typid == InvalidOid)
		typid = DATEOID;
	if (kind == SIFT_PDIM_MONTH)
	{
		if (!sift_calendar_date_timestamp(sift_pag_month_first_day((int32) grp->keys[dim]), &ts))
			return false;
	}
	else if (kind == SIFT_PDIM_INT64 && date_source)
	{
		if (!sift_calendar_date_timestamp(grp->keys[dim], &ts))
			return false;
	}
	else
		ts = grp->keys[dim];
	if (!sift_calendar_trunc(ts, stride, &trunc_ts))
		return false;
	if (typid == DATEOID)
	{
		int32		d0;

		if (!sift_ts_finite(trunc_ts))
			return false;
		d0 = (int32) sift_pag_floor_div(trunc_ts, SIFT_PAG_DAY_US);
		if (check_tz)
		{
			bool		ok = false;

			d0 = sift_agg_preagg_cal_start_date(d0, stride, &ok);
			if (!ok)
				return false;
		}
		*out = d0;
		return true;
	}
	*out = trunc_ts;
	return true;
}

ZoneVerdict
sift_agg_preagg_month_pred_verdict(const SiftColPred *p, int32 month_id)
{
	const int64 lo = sift_pag_month_first_day(month_id);
	const int64 hi = (int64) sift_pag_month_first_day(month_id + 1) - 1;
	const int64 c = p->nvals > 0 ? p->vals[0].v.i : 0;

	switch (p->op)
	{
		case SIFT_COLOP_LT:
			return hi < c ? Z_ALL : lo >= c ? Z_NONE : Z_MAYBE;
		case SIFT_COLOP_LE:
			return hi <= c ? Z_ALL : lo > c ? Z_NONE : Z_MAYBE;
		case SIFT_COLOP_GT:
			return lo > c ? Z_ALL : hi <= c ? Z_NONE : Z_MAYBE;
		case SIFT_COLOP_GE:
			return lo >= c ? Z_ALL : hi < c ? Z_NONE : Z_MAYBE;
		default:
			return Z_MAYBE;
	}
}

static int
cal_dim_rank(SiftPreaggDimKind kind)
{
	switch (kind)
	{
		case SIFT_PDIM_INT64:		return 0;
		case SIFT_PDIM_DATE_MINUTE:
		case SIFT_PDIM_TS_MINUTE:	return 1;
		case SIFT_PDIM_DATE_HOUR:
		case SIFT_PDIM_TS_HOUR:		return 2;
		case SIFT_PDIM_DATE_DAY:
		case SIFT_PDIM_TS_DAY:		return 3;
		case SIFT_PDIM_DATE_WEEK:
		case SIFT_PDIM_TS_WEEK:		return 4;
		case SIFT_PDIM_MONTH:
		case SIFT_PDIM_DATE_MONTH:
		case SIFT_PDIM_TS_MONTH:	return 5;
		case SIFT_PDIM_DATE_QUARTER:
		case SIFT_PDIM_TS_QUARTER:	return 6;
		case SIFT_PDIM_DATE_YEAR:
		case SIFT_PDIM_TS_YEAR:		return 7;
		default:					return 99;
	}
}

int
sift_agg_preagg_find_cal_dim(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							 int raw_leaf, int phys_leaf,
							 int64 target_stride, int64 origin, bool date_source)
{
	int			best = -1,
				best_rank = 99;

	for (int d = 0; phys_leaf >= 0 && d < cd->ndims; d++)
	{
		const SiftPreaggDimKind kind = cd->dim_kind[d];
		const int	rank = cal_dim_rank(kind);
		bool		ok = false;

		if (cd->dim_leaf[d] != phys_leaf || rank >= best_rank)
			continue;
		if (kind == SIFT_PDIM_INT64)
		{
			if (raw_leaf >= 0)
			{
				const SiftColType t = o->schema->cols[raw_leaf].type;

				ok = date_source ? (t == SIFT_COLT_DATE) : (t == SIFT_COLT_TIMESTAMP || t == SIFT_COLT_TIMESTAMPTZ);
			}
			else if (date_source)
				ok = true;
		}
		else if (kind == SIFT_PDIM_MONTH)
			ok = date_source && origin == 0 && sift_preagg_trunc_refines(SIFT_DATEBIN_MONTH, target_stride);
		else
		{
			const int64 stride = sift_preagg_trunc_stride(kind);

			ok = stride != 0 && sift_preagg_trunc_is_date(kind) == date_source &&
				sift_preagg_trunc_refines(stride, target_stride) &&
				(origin == 0 || (stride > 0 && target_stride > 0 && origin % stride == 0));
		}
		if (ok)
		{
			best = d;
			best_rank = rank;
		}
	}
	return best;
}

static ZoneVerdict
vqual_cell_verdict(const SiftPreaggVqual *vq, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim)
{
	const SiftPreaggDimKind kind = cd->dim_kind[dim];

	if (sift_agg_preagg_date_day_dim(kind))
	{
		int32		day;

		if (kind == SIFT_PDIM_DATE_DAY && !sift_ts_finite(grp->keys[dim]))
			return Z_MAYBE;
		day = sift_agg_preagg_cell_day(cd, grp, dim);
		if (day == PG_INT32_MIN || day == PG_INT32_MAX)
			return Z_MAYBE;
		for (int s = 0; s < vq->nspans; s++)
			if (day >= vq->lo[s] && day <= vq->hi[s])
				return Z_ALL;
		return Z_NONE;
	}
	if (kind == SIFT_PDIM_DATE_MONTH && !sift_ts_finite(grp->keys[dim]))
		return Z_MAYBE;
	return sift_agg_preagg_vqual_month(vq, sift_agg_preagg_cell_month(cd, grp, dim));
}

void
sift_agg_preagg_elem_bind_cube(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							   const SiftColPred *preds, int npred, const SiftPreaggPredBind *pbind,
							   int range_leaf, int month_leaf, SiftPreaggElemBind *eb, int *score_io)
{
	const int64 target_stride = eb->cal_stride != 0 ? eb->cal_stride : SIFT_DATEBIN_MONTH;
	const bool	date_source = eb->cal_stride != 0 ? eb->cal_date_source : true;

	for (int k = 0; k < npred; k++)
	{
		eb->pred_dim[k] = -1;
		if (pbind->pred_nf_dim[k] >= 0 || bms_is_member(k, pbind->implied))
			continue;
		{
			const int	leaf = sift_f2_offer_leaf(o, preds[k].col);
			int			best_rank = 99;

			for (int d = 0; leaf >= 0 && d < cd->ndims; d++)
				if (cd->dim_leaf[d] == leaf &&
					sift_agg_preagg_pred_on_dim(&o->schema->cols[preds[k].col], &preds[k], cd->dim_kind[d]))
				{
					const int	rank = cal_dim_rank(cd->dim_kind[d]);

					if (eb->pred_dim[k] < 0 || rank < best_rank)
					{
						eb->pred_dim[k] = d;
						best_rank = rank;
					}
				}
		}
		if (eb->pred_dim[k] < 0)
		{
			bool		partial_month = false;
			const int	leaf = sift_f2_offer_leaf(o, preds[k].col);

			for (int d = 0; leaf >= 0 && d < cd->ndims; d++)
				if (cd->dim_leaf[d] == leaf &&
					sift_agg_preagg_pred_partial_month_dim(&o->schema->cols[preds[k].col], &preds[k], cd->dim_kind[d]))
				{
					partial_month = true;
					break;
				}
			*score_io += partial_month ? 50 :
				(preds[k].op == SIFT_COLOP_ISNULL || preds[k].op == SIFT_COLOP_NOTNULL) ? 200 : 1000;
		}
	}
	eb->range_month_dim = range_leaf >= 0 ?
		sift_agg_preagg_find_cal_dim(o, cd, range_leaf, sift_f2_offer_leaf(o, range_leaf),
									 SIFT_DATEBIN_MONTH, 0, true) : -1;
	if (range_leaf >= 0 &&
		(eb->range_month_dim < 0 ||
		 (eb->range_day_only && !sift_agg_preagg_date_day_dim(cd->dim_kind[eb->range_month_dim]))))
		*score_io += 50;
	eb->month_key_dim = month_leaf >= 0 ?
		sift_agg_preagg_find_cal_dim(o, cd, month_leaf, sift_f2_offer_leaf(o, month_leaf), target_stride, 0, date_source) : -1;
	if (month_leaf >= 0 && eb->month_key_dim < 0)
		*score_io += 50;
	eb->vq_month_dim = (eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied && eb->vq->vartype == DATEOID) ?
		sift_agg_preagg_find_cal_dim(o, cd, -1, eb->vq->leaf, SIFT_DATEBIN_MONTH, 0, true) : -1;
	if (eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied && eb->vq_month_dim < 0)
		*score_io += 50;
	for (int k = 0; eb->vq != NULL && k < eb->vq->nexcl; k++)
	{
		const SiftColPred *ep = &eb->vq->excl[k];
		const int	leaf = sift_f2_offer_leaf(o, ep->col);
		int			best_rank = 99;

		eb->excl_dim[k] = -1;
		for (int d = 0; leaf >= 0 && d < cd->ndims; d++)
			if (cd->dim_leaf[d] == leaf &&
				sift_agg_preagg_pred_on_dim(&o->schema->cols[ep->col], ep, cd->dim_kind[d]))
			{
				const int	rank = cal_dim_rank(cd->dim_kind[d]);

				if (eb->excl_dim[k] < 0 || rank < best_rank)
				{
					eb->excl_dim[k] = d;
					best_rank = rank;
				}
			}
		if (eb->excl_dim[k] < 0)
			*score_io += 1000;
	}
	for (int k = 0; eb->vq != NULL && k < eb->vq->ndpred; k++)
	{
		const SiftPreaggDictPred *dp = &eb->vq->dpred[k];
		const int	leaf = sift_f2_offer_leaf(o, dp->col);

		eb->dpred_dim[k] = leaf >= 0 ? sift_agg_preagg_find_dim_kind(cd, leaf, SIFT_PDIM_DICT32) : -1;
		if (eb->dpred_dim[k] < 0)
			*score_io += 1000;
	}
}

bool
sift_agg_preagg_elem_cal_ok(const SiftF2GranOffer *o, MemoryContext pcx, int month_leaf,
							const SiftPreaggPredBind *pbind, SiftPreaggElemBind *eb,
							bool *has_const_month, int64 *const_month)
{
	const int	phys = month_leaf >= 0 ? sift_f2_offer_leaf(o, month_leaf) : -1;
	const int64 stride = eb->cal_stride != 0 ? eb->cal_stride : SIFT_DATEBIN_MONTH;
	const Oid	typid = eb->cal_typid != InvalidOid ? eb->cal_typid : DATEOID;
	const bool	date_source = eb->cal_stride != 0 ? eb->cal_date_source : true;
	const SiftZone *z;
	int64		ts0,
				ts1,
				t0,
				t1,
				val;

	if (month_leaf < 0 || eb->month_key_dim >= 0)
		return true;
	if (o->gd == NULL)
		return false;
	if (!eb->month_zones_done)
	{
		eb->month_zones = sift_agg_preagg_read_zones(o, pcx, phys);
		eb->month_zones_done = true;
	}
	if (phys < 0 || eb->month_zones == NULL || sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, phys))
		return false;
	z = &eb->month_zones[o->g];
	if (z->nnull != 0 || !sift_zone_has_int_range(z))
		return false;
	if (date_source)
	{
		if (z->min < SIFT_PAG_MONTH_DAY_MIN || z->max > SIFT_PAG_MONTH_DAY_MAX ||
			!sift_calendar_date_timestamp(z->min, &ts0) || !sift_calendar_date_timestamp(z->max, &ts1))
			return false;
	}
	else
	{
		ts0 = z->min;
		ts1 = z->max;
	}
	if (!sift_calendar_trunc(ts0, stride, &t0) || !sift_calendar_trunc(ts1, stride, &t1) || t0 != t1)
		return false;
	if (typid == DATEOID)
	{
		bool		ok = false;
		int32		d0;

		if (!sift_ts_finite(t0))
			return false;
		d0 = sift_agg_preagg_cal_start_date((int32) sift_pag_floor_div(t0, SIFT_PAG_DAY_US), stride, &ok);
		if (!ok)
			return false;
		val = d0;
	}
	else
		val = t0;
	if (const_month != NULL)
		*const_month = val;
	if (has_const_month != NULL)
		*has_const_month = true;
	return true;
}

bool
sift_agg_preagg_elem_post_vis_ok(const SiftF2GranOffer *o, MemoryContext pcx, const SiftPreaggCubeDesc *cd,
								 const struct SiftStarDim *rdim, int range_leaf, int month_leaf,
								 bool distinct_pay, const int *rpay, int nkeys,
								 const SiftPreaggPredBind *pbind, SiftPreaggElemBind *eb,
								 bool *use_vq_cells, bool *use_month_cells,
								 bool *has_const_month, int64 *const_month, bool *pruned,
								 uint32 **match_rows, uint32 *match_cap, uint32 *nmatch)
{
	*use_vq_cells = false;
	*use_month_cells = false;
	*has_const_month = false;
	*const_month = 0;
	*pruned = false;
	*nmatch = 1;
	if (eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied)
	{
		ZoneVerdict zv;

		if (o->gd == NULL)
		{
			if (eb->vq_month_dim < 0)
				return false;
			for (uint32 g = 0; g < o->desc->ngranules; g++)
				if (sift_f2_exc_has(pbind->exc, pbind->nexc, g, eb->vq->leaf))
					return false;
			*use_vq_cells = true;
		}
		else
		{
			const bool	exc = sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, eb->vq->leaf);

			if (!eb->vq_zones_done)
			{
				eb->vq_zones = sift_agg_preagg_read_zones(o, pcx, eb->vq->leaf);
				eb->vq_zones_done = true;
			}
			zv = sift_agg_preagg_vqual_zone(eb->vq, eb->vq_zones != NULL ? &eb->vq_zones[o->g] : NULL, o->gd->nrows, exc);
			if (zv == Z_NONE)
			{
				*pruned = true;
				return true;
			}
			if (zv == Z_MAYBE)
			{
				if (eb->vq_month_dim < 0)
					return false;
				*use_vq_cells = true;
			}
		}
	}
	if (eb->vq != NULL && eb->vq->nexcl > 0)
	{
		for (int k = 0; k < eb->vq->nexcl; k++)
		{
			const int	phys = sift_f2_offer_leaf(o, eb->vq->excl[k].col);

			if (eb->excl_dim[k] < 0 || phys < 0)
				return false;
			if (o->gd != NULL)
			{
				if (sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, phys))
					return false;
			}
			else
				for (uint32 g = 0; g < o->desc->ngranules; g++)
					if (sift_f2_exc_has(pbind->exc, pbind->nexc, g, phys))
						return false;
		}
	}
	if (eb->vq != NULL && eb->vq->ndpred > 0)
	{
		for (int k = 0; k < eb->vq->ndpred; k++)
		{
			const int	phys = sift_f2_offer_leaf(o, eb->vq->dpred[k].col);

			if (eb->dpred_dim[k] < 0 || phys < 0)
				return false;
			if (o->gd != NULL)
			{
				if (sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, phys))
					return false;
			}
			else
				for (uint32 g = 0; g < o->desc->ngranules; g++)
					if (sift_f2_exc_has(pbind->exc, pbind->nexc, g, phys))
						return false;
		}
	}
	if (!sift_agg_preagg_elem_cal_ok(o, pcx, month_leaf, pbind, eb, has_const_month, const_month))
		return false;
	if (rdim != NULL)
	{
		if (!sift_agg_preagg_range_match_month(o, pcx, rdim, range_leaf, cd, eb->range_month_dim,
											   unconstify(SiftPreaggPredBind *, pbind),
											   distinct_pay, rpay, nkeys, use_month_cells,
											   match_rows, match_cap, nmatch))
			return false;
		if (*nmatch == 0 && !*use_month_cells)
		{
			*pruned = true;
			return true;
		}
	}
	return true;
}

bool
sift_agg_preagg_star_dim_has(const SiftStarDim *dim, int64 key)
{
	if (dim == NULL || dim->nrows == 0)
		return false;
	if (dim->dense)
		return sift_star_dense_row(dim, key) != 0;
	{
		const uint64 h = sift_star_mix64(sift_star_mix64((uint64) key));
		uint32		slot = (uint32) h & (dim->ht_cap - 1);

		for (; dim->head[slot] != 0; slot = (slot + 1) & (dim->ht_cap - 1))
		{
			const uint32 r0 = dim->head[slot] - 1;

			if (!dim->null[0][r0] && dim->col[0][r0] == (uint64) key)
				return true;
		}
		return false;
	}
}

bool
sift_agg_preagg_add_filter_dim(const SiftStarDim *dim, int raw_leaf,
							   SiftPreaggFilterDim *fdims, int *nfdims)
{
	const SiftStarPush push = sift_star_push(dim, 0);

	if (dim->shape.null_safe != 0 || push.kind != SSP_EXACT ||
		push.nkeys <= (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES) ||
		*nfdims >= SIFT_STAR_MAX_DIMS)
		return false;
	fdims[(*nfdims)++] = (SiftPreaggFilterDim) {.dim = dim, .raw_leaf = raw_leaf};
	return true;
}

bool
sift_agg_preagg_dim_keys_ok(const SiftStarDim *dim, const int *fslots, int slot)
{
	if (dim->shape.nkeys < 1 || dim->shape.kcls[0] != SSC_INT)
		return false;
	for (int k = 1; k < dim->shape.nkeys; k++)
		if (fslots[k] != slot || dim->shape.kcls[k] != SSC_INT)
			return false;
	return true;
}

bool
sift_agg_preagg_dim_filter_ok(const SiftStarDim *dim, const int *fslots, int slot,
							  int raw_leaf, const SiftColPred *preds, int npred,
							  bool allow_eq, SiftPreaggFilterDim *fdims, int *nfdims)
{
	if (!sift_agg_preagg_dim_keys_ok(dim, fslots, slot))
		return false;
	for (int k = 0; k < npred; k++)
		if (preds[k].col == raw_leaf &&
			(preds[k].op == SIFT_COLOP_IN || (allow_eq && preds[k].op == SIFT_COLOP_EQ)) &&
			sift_f2_unnest_in_dim_keys(&preds[k], dim))
			return true;
	return sift_agg_preagg_add_filter_dim(dim, raw_leaf, fdims, nfdims);
}

bool
sift_agg_preagg_elem_bind_fdims(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
								const SiftPreaggFilterDim *fdims, int nfdims,
								SiftPreaggElemBind *eb)
{
	eb->fdims = fdims;
	eb->nfdims = nfdims;
	for (int i = 0; i < nfdims; i++)
	{
		const int	phys = sift_f2_offer_leaf(o, fdims[i].raw_leaf);
		const int	fd = phys >= 0 ? sift_agg_preagg_find_dim(cd, phys) : -1;

		if (fd < 0)
			return false;
		eb->fdim_cube[i] = fd;
	}
	return true;
}

bool
sift_agg_preagg_elem_cell_passes(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
								 const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
								 const SiftPreaggGroupHdr *grp, const SiftPreaggPredBind *pbind,
								 const SiftPreaggElemBind *eb, struct SiftPredSet *psets,
								 int key_dim, bool is_per_fact, bool use_vq_cells)
{
	if (is_per_fact && *sift_pag_fact_count(cd, grp) == 0)
		return false;
	if (!is_per_fact && key_dim >= 0 && ((grp->dim_null_mask >> key_dim) & 1))
		return false;
	if (pbind->nf_dim >= 0 &&
		(pbind->nf_want > 1 || (grp->keys[pbind->nf_dim] != 0) != (pbind->nf_want == 1)))
		return false;
	for (int i = 0; i < eb->nfdims; i++)
	{
		const int	fd = eb->fdim_cube[i];

		if (fd < 0 || ((grp->dim_null_mask >> fd) & 1) ||
			!sift_agg_preagg_star_dim_has(eb->fdims[i].dim, grp->keys[fd]))
			return false;
	}
	if (!sift_agg_preagg_cell_preds_pass(o, preds, npred, cd, dicts, grp, eb->pred_dim, psets))
		return false;
	if (eb->vq != NULL && eb->vq->nexcl > 0)
		for (int k = 0; k < eb->vq->nexcl; k++)
			if (eb->excl_dim[k] >= 0 &&
				!sift_agg_preagg_dim_passes(cd, dicts, grp, eb->excl_dim[k], &eb->vq->excl[k],
											eb->excl_psets != NULL ? &eb->excl_psets[k] : NULL))
				return false;
	if (eb->vq != NULL && eb->vq->ndpred > 0)
	{
		SiftPreaggElemBind *mut_eb = unconstify(SiftPreaggElemBind *, eb);

		if (mut_eb->dpred_masks == NULL)
			mut_eb->dpred_masks = palloc0(eb->vq->ndpred * sizeof(SiftPreaggDictMask));
		for (int k = 0; k < eb->vq->ndpred; k++)
		{
			const int	d = eb->dpred_dim[k];
			SiftPreaggDictMask *mask = &mut_eb->dpred_masks[k];

			if (d < 0)
				continue;
			if (mask->dict != &dicts[d].d)
				sift_agg_preagg_dpred_eval_mask(&eb->vq->dpred[k], &dicts[d].d, mask, CurrentMemoryContext);
			if ((grp->dim_null_mask >> d) & 1)
			{
				if (!mask->null_pass)
					return false;
			}
			else
			{
				const uint32 code = sift_granule_dict_code(grp->keys[d], &dicts[d].d);

				if (code >= mask->n || !((mask->bits[code >> 6] >> (code & 63)) & 1))
					return false;
			}
		}
	}
	if (use_vq_cells &&
		(((grp->dim_null_mask >> eb->vq_month_dim) & 1) ||
		 vqual_cell_verdict(eb->vq, cd, grp, eb->vq_month_dim) != Z_ALL))
		return false;
	return true;
}

bool
sift_agg_preagg_elem_verify_cells(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
								  const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
								  const SiftPreaggGran *gran, const SiftPreaggPredBind *pbind,
								  const SiftPreaggElemBind *eb, struct SiftPredSet *psets,
								  int key_dim, bool is_per_fact, bool use_vq_cells, bool check_month_tz)
{
	if (!use_vq_cells && !check_month_tz)
		return true;
	for (uint32 c = 0; c < gran->ncells; c++)
	{
		const SiftPreaggGroupHdr *grp = sift_pag_group(cd, gran->cells, c);

		if (grp->row_count == 0 ||
			!sift_agg_preagg_elem_cell_passes(o, preds, npred, cd, dicts, grp, pbind, eb, psets,
											  key_dim, is_per_fact, false))
			continue;
		if (use_vq_cells)
		{
			ZoneVerdict mv;

			if ((grp->dim_null_mask >> eb->vq_month_dim) & 1)
				continue;
			mv = vqual_cell_verdict(eb->vq, cd, grp, eb->vq_month_dim);
			if (mv == Z_MAYBE)
				return false;
			if (mv != Z_ALL)
				continue;
		}
		if (check_month_tz && !((grp->dim_null_mask >> eb->month_key_dim) & 1))
		{
			int64		dummy;

			if (!sift_agg_preagg_cal_value(cd, grp, eb->month_key_dim, eb->cal_stride, eb->cal_typid,
										   eb->cal_stride != 0 ? eb->cal_date_source : true, true, &dummy))
				return false;
		}
	}
	return true;
}

void
sift_agg_preagg_dist_dvals_grow(MemoryContext cx, int64 **dvals, uint32 *cap, uint32 need)
{
	MemoryContext old;

	if (need <= *cap)
		return;
	old = MemoryContextSwitchTo(cx);
	*dvals = *dvals ? repalloc(*dvals, need * sizeof(int64)) : palloc(need * sizeof(int64));
	*cap = need;
	MemoryContextSwitchTo(old);
}

void
sift_agg_preagg_month_vec_put(void *data, uint64 *valid, bool i32, const SiftPreaggCubeDesc *cd,
							  const SiftPreaggElemBind *eb, bool has_const, int64 const_month,
							  const SiftPreaggGroupHdr *grp, uint32 n)
{
	int64		val;

	if (has_const)
		val = const_month;
	else if ((grp->dim_null_mask >> eb->month_key_dim) & 1)
		return;
	else
	{
		const bool	ok = sift_agg_preagg_cal_value(cd, grp, eb->month_key_dim, eb->cal_stride, eb->cal_typid,
												   eb->cal_stride != 0 ? eb->cal_date_source : true, false, &val);

		SIFT_INVARIANT(ok, "sift: preagg calendar value is outside the verified date range");
	}
	if (i32)
		((int32 *) data)[n] = (int32) val;
	else
		((int64 *) data)[n] = val;
	valid[n >> 6] |= UINT64CONST(1) << (n & 63);
}

void
sift_agg_preagg_pred_bind_alloc(SiftPreaggPredBind *pbind, int npred, bool zones)
{
	const int	n = Max(npred, 1);

	pbind->pred_nf_dim = palloc(n * sizeof(int));
	pbind->pred_nf_want = palloc(n);
	if (zones)
	{
		pbind->pred_zones = palloc0(n * sizeof(SiftZone *));
		pbind->pred_zones_done = palloc0(n * sizeof(bool));
	}
}
