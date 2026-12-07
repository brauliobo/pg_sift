/*
 * col/f2/agg/preagg_dist.c - 3-tier COUNT(DISTINCT) resolution shared by map_preagg.c and two_preagg.c (col/f2/agg/preagg_dist.h).
 */
/* check-memory: allow-allocs zone tables are bounded by the granules of one part */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/f2.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/part/pin_scan.h"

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

		if (d->parent < 0 && d->lane == 0 && !sift_col_def_is_wide(d) && sift_f2_offer_leaf(o, c) == part_leaf)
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
		sift_agg_preagg_dist_dict(o, phys_leaf, is_str, &ddict[d]))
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
	for (int j = 0; j < naggs; j++)
	{
		if (dist_mode[j] == DIST_SRC_NONE || dist_mode[j] == DIST_SRC_DIM)
			continue;
		if (dist_mode[j] == DIST_SRC_ZONE_CONST)
		{
			const SiftZone *z;

			if (!dist_zones_done[j])
			{
				dist_zones[j] = sift_agg_preagg_read_zones(o, pcx, dist[j]);
				dist_zones_done[j] = true;
			}
			if (dist_zones[j] == NULL || sift_f2_exc_has(pbind->exc, pbind->nexc, o->g, dist[j]))
				return false;
			z = &dist_zones[j][o->g];
			if (z->nnull != o->gd->nrows && (z->nnull != 0 || !sift_zone_has_int_range(z) || z->min != z->max))
				return false;
		}
		else if (!sift_agg_preagg_dist_gran_ok(cd, gran, 1, &dist[j], &dist_str[j], bin_mask != NULL ? &bin_mask[j] : NULL))
			return false;
	}
	return true;
}
