/*
 * col/f2/agg/preagg_dist.c - 3-tier COUNT(DISTINCT) resolution shared by map_preagg.c and two_preagg.c (col/f2/agg/preagg_dist.h).
 */
/* check-memory: allow-allocs zone tables are bounded by the granules of one part */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/f2.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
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
	pfree(unconstify(SiftZone *, zones));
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
	const SiftSecDirEntry *zs = sift_part_section(o->part, SEC_ZONES);
	const uint32 ng = o->part->hdr.ngranules;
	SiftZone   *z;
	MemoryContext old;

	if (zs == NULL || phys < 0 || phys >= o->part->hdr.ncols ||
		zs->len != (uint64) o->part->hdr.ncols * ng * sizeof(SiftZone))
		return NULL;
	old = MemoryContextSwitchTo(pcx);
	z = palloc(ng * sizeof(SiftZone));
	sift_part_read_section_bytes(o->rel, o->part, zs, (uint64) phys * ng * sizeof(SiftZone), (uint64) ng * sizeof(SiftZone), z);
	MemoryContextSwitchTo(old);
	return z;
}

bool
sift_agg_preagg_dist3_gran_ok(const SiftF2GranOffer *o, MemoryContext pcx,
							  const SiftPreaggCubeDesc *cd, const SiftPreaggGran *gran,
							  int naggs, const uint8 *dist_mode, const int *dist,
							  const bool *dist_str, const uint8 *bin_mask,
							  const SiftPreaggPredBind *pbind,
							  const SiftZone **dist_zones, bool *dist_zones_done)
{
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
				ld = palloc(Max(naggs, 1) * sizeof(int));
				ls = palloc(Max(naggs, 1) * sizeof(bool));
				if (bin_mask != NULL)
					lb = palloc(Max(naggs, 1));
			}
			ld[nl] = dist[j];
			ls[nl] = dist_str[j];
			if (lb != NULL)
				lb[nl] = bin_mask[j];
			nl++;
		}
	}
	if (ok && nl > 0)
		ok = sift_agg_preagg_dist_gran_ok(cd, gran, nl, ld, ls, lb);
	if (ld != NULL)
	{
		pfree(ld);
		pfree(ls);
		if (lb != NULL)
			pfree(lb);
	}
	return ok;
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

	return cd->dim_kind[dim] == SIFT_PDIM_MONTH ? (int32) key : sift_pag_date_month((int32) (key / SIFT_PAG_DAY_US));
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
find_month_dim(const SiftPreaggCubeDesc *cd, int leaf)
{
	for (int d = 0; leaf >= 0 && d < cd->ndims; d++)
		if (cd->dim_leaf[d] == leaf && sift_agg_preagg_month_dim(cd->dim_kind[d]))
			return d;
	return -1;
}

void
sift_agg_preagg_elem_bind_cube(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
							   const SiftColPred *preds, int npred, const SiftPreaggPredBind *pbind,
							   int range_leaf, int month_leaf, SiftPreaggElemBind *eb, int *score_io)
{
	for (int k = 0; k < npred; k++)
	{
		eb->pred_dim[k] = -1;
		if (pbind->pred_nf_dim[k] >= 0 || bms_is_member(k, pbind->implied))
			continue;
		{
			const int	leaf = sift_f2_offer_leaf(o, preds[k].col);

			for (int d = 0; leaf >= 0 && d < cd->ndims; d++)
				if (cd->dim_leaf[d] == leaf &&
					sift_agg_preagg_pred_on_dim(&o->schema->cols[preds[k].col], &preds[k], cd->dim_kind[d]))
				{
					eb->pred_dim[k] = d;
					break;
				}
		}
		if (eb->pred_dim[k] < 0)
			*score_io += (preds[k].op == SIFT_COLOP_ISNULL || preds[k].op == SIFT_COLOP_NOTNULL) ? 200 : 1000;
	}
	eb->range_month_dim = range_leaf >= 0 ?
		find_month_dim(cd, sift_f2_offer_leaf(o, range_leaf)) : -1;
	if (range_leaf >= 0 && eb->range_month_dim < 0)
		*score_io += 50;
	eb->month_key_dim = month_leaf >= 0 ?
		find_month_dim(cd, sift_f2_offer_leaf(o, month_leaf)) : -1;
	if (month_leaf >= 0 && eb->month_key_dim < 0)
		*score_io += 50;
	eb->vq_month_dim = (eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied && eb->vq->vartype == DATEOID) ?
		find_month_dim(cd, eb->vq->leaf) : -1;
	if (eb->vq != NULL && !eb->vq->always_true && !eb->vq_implied && eb->vq_month_dim < 0)
		*score_io += 50;
}

bool
sift_agg_preagg_elem_post_vis_ok(const SiftF2GranOffer *o, MemoryContext pcx, const SiftPreaggCubeDesc *cd,
								 const struct SiftStarDim *rdim, int range_leaf, int month_leaf,
								 bool distinct_pay, const int *rpay, int nkeys,
								 const SiftPreaggPredBind *pbind, SiftPreaggElemBind *eb,
								 bool *use_vq_cells, bool *use_month_cells,
								 bool *has_const_month, int32 *const_month, bool *pruned,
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
	if (month_leaf >= 0 && eb->month_key_dim < 0)
	{
		const int	phys = sift_f2_offer_leaf(o, month_leaf);
		const SiftZone *z;
		int32		m0,
					m1;
		bool		ok = false;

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
		if (z->nnull != 0 || !sift_zone_has_int_range(z) ||
			z->min < SIFT_PAG_MONTH_DAY_MIN || z->max > SIFT_PAG_MONTH_DAY_MAX)
			return false;
		m0 = sift_pag_date_month((int32) z->min);
		m1 = sift_pag_date_month((int32) z->max);
		if (m0 != m1)
			return false;
		*const_month = sift_agg_preagg_month_start_date(m0, &ok);
		if (!ok)
			return false;
		*has_const_month = true;
	}
	if (rdim != NULL)
	{
		if (o->gd == NULL)
			return false;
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
	if (!sift_agg_preagg_cell_preds_pass(o, preds, npred, cd, dicts, grp, eb->pred_dim, psets))
		return false;
	if (use_vq_cells &&
		(((grp->dim_null_mask >> eb->vq_month_dim) & 1) ||
		 sift_agg_preagg_vqual_month(eb->vq, sift_agg_preagg_cell_month(cd, grp, eb->vq_month_dim)) != Z_ALL))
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
			if (cd->dim_kind[eb->vq_month_dim] == SIFT_PDIM_DATE_MONTH && !sift_ts_finite(grp->keys[eb->vq_month_dim]))
				return false;
			mv = sift_agg_preagg_vqual_month(eb->vq, sift_agg_preagg_cell_month(cd, grp, eb->vq_month_dim));
			if (mv == Z_MAYBE)
				return false;
			if (mv != Z_ALL)
				continue;
		}
		if (check_month_tz && !((grp->dim_null_mask >> eb->month_key_dim) & 1))
		{
			bool		ok = false;

			if (cd->dim_kind[eb->month_key_dim] == SIFT_PDIM_DATE_MONTH && !sift_ts_finite(grp->keys[eb->month_key_dim]))
				return false;
			(void) sift_agg_preagg_month_start_date(sift_agg_preagg_cell_month(cd, grp, eb->month_key_dim), &ok);
			if (!ok)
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
sift_agg_preagg_month_vec_put(void *data, uint64 *valid, bool i32, const SiftPreaggCubeDesc *cd, int month_key_dim,
							  bool has_const, int32 const_month, const SiftPreaggGroupHdr *grp, uint32 n)
{
	int32		d0;
	bool		ok = false;

	if (has_const)
		d0 = const_month;
	else if ((grp->dim_null_mask >> month_key_dim) & 1)
		return;
	else
	{
		d0 = sift_agg_preagg_month_start_date(sift_agg_preagg_cell_month(cd, grp, month_key_dim), &ok);
		SIFT_INVARIANT(ok, "sift: preagg month %d is outside the verified month-date range", (int) grp->keys[month_key_dim]);
	}
	if (i32)
		((int32 *) data)[n] = d0;
	else
		((int64 *) data)[n] = (int64) d0;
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
