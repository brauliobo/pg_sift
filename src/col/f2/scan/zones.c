/*
 * col/f2/scan/zones.c - the zone tests a scan of an index of format major 2 holds beyond the conjunction of its predicates (SiftColPrune, sift_f2_scan_set_zones): a granule is ruled out
 * when the zones of its leaves leave no row that passes one of them, an OR being kept when one of its kids may hold such a row.
 */
#include "postgres.h"

#include "agg/sip.h"
#include "col/f2/scan/int.h"
#include "col/f2/store/scan.h"
#include "col/granule/part/range_zone.h"

void
sift_f2_scan_set_zones(IndexScanDesc scan, const SiftColPrune *zones, int nzones)
{
	F2Scan	   *s = scan->opaque;

	s->zones = zones;
	s->nzones = nzones;
}

static bool
table_range_admits(Relation rel, SiftF2PartPin *pin, const SiftColPrune *z, uint32 g, uint32 nrows,
				   const SiftVariantExcSummary *exc, int nexc, const int16 *phys)
{
	const int	head = z->range_head - 1;
	const int	leaf = phys != NULL ? phys[head] : head;
	const SiftRangeZone *range = leaf >= 0 ? sift_f2_pin_range_zone(rel, pin, g, leaf, z->range_type) : NULL;
	const SiftColDef d = {.store = SIFT_COLS_INT,.parent = -1};

	if (range == NULL)
		return true;
	if (range->nvalues == 0)
		return false;
	for (int k = 0; k < z->npreds; k++)
	{
		const int	b = z->preds[k].col - z->range_head;
		const SiftZone zone = {.min = range->min[b],.max = range->max[b],.nnull = nrows - range->nvalues};
		const bool	has_exc = leaf >= 0 && sift_f2_exc_blocks_pred(rel, pin, pin ? pin->part : NULL, &d, &z->preds[k], exc, nexc, g, leaf);

		if (sift_f2_zone_verdict(&d, &z->preds[k], &zone, nrows, has_exc, NULL) == Z_NONE)
			return false;
	}
	return true;
}

bool
sift_f2_zone_admits(Relation rel, const struct SiftColSchema *schema, SiftF2PartPin *pin, const SiftColPrune *z, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc,
					const int16 *phys)
{
	if (z->sip != NULL)
	{
		const int	leaf = phys != NULL ? phys[z->sip_col] : z->sip_col;
		const SiftZone *zones = leaf >= 0 ? sift_f2_pin_zones(rel, pin, leaf) : NULL;

		if (zones != NULL && !sift_f2_exc_has(exc, nexc, g, leaf) &&
			sift_zone_has_int_range(&zones[g]) &&
			!sift_sip_probe_granule(z->sip, zones[g].min, zones[g].max, z->sip_stats))
			return false;
	}
	if (z->range_head > 0)
	{
		if (!table_range_admits(rel, pin, z, g, nrows, exc, nexc, phys))
			return false;
	}
	else
	{
		for (int k = 0; k < z->npreds; k++)
		{
			const SiftColPred *p = &z->preds[k];
			const int	leaf = phys != NULL ? phys[p->col] : p->col;
			const SiftZone *zones = leaf >= 0 ? sift_f2_pin_zones(rel, pin, leaf) : NULL;
			const SiftColDef *def = &schema->cols[p->col];
			bool		has_exc;

			if (zones == NULL)
				continue;
			has_exc = sift_f2_exc_blocks_pred(rel, pin, pin ? pin->part : NULL, def, p, exc, nexc, g, leaf);
			if (sift_col_def_range_lane(def) && zones[g].nnull > 0)
			{
				const int	head = phys != NULL ? phys[p->col - def->lane] : leaf - def->lane;
				const SiftZone *heads = head >= 0 ? sift_f2_pin_zones(rel, pin, head) : NULL;

				if (heads == NULL || zones[g].nnull > heads[g].nnull ||
					sift_f2_exc_blocks_pred(rel, pin, pin ? pin->part : NULL, &schema->cols[p->col - def->lane], p, exc, nexc, g, head))
					continue;
			}
			if (sift_f2_zone_verdict(def, p, &zones[g], nrows, has_exc, NULL) == Z_NONE)
				return false;
		}
	}
	for (int i = 0; i < z->nkids; i++)
		if (sift_f2_zone_admits(rel, schema, pin, &z->kids[i], g, nrows, exc, nexc, phys) == z->any)
			return z->any;
	return !z->any || z->nkids == 0;
}

static void
tree_leaves(const SiftColPrune *z, bool *leaves)
{
	if (z->sip != NULL)
		leaves[z->sip_col] = true;
	if (z->range_head > 0)
		leaves[z->range_head - 1] = true;
	else
		for (int k = 0; k < z->npreds; k++)
			leaves[z->preds[k].col] = true;
	for (int i = 0; i < z->nkids; i++)
		tree_leaves(&z->kids[i], leaves);
}

void
sift_f2_zones_leaves(const F2Scan *s, bool *leaves)
{
	for (int i = 0; i < s->nzones; i++)
		tree_leaves(&s->zones[i], leaves);
}

bool
sift_f2_zones_exclude(Relation rel, const F2Scan *s, const SiftColSchema *schema, SiftF2PartPin *pin, uint32 g, uint32 nrows, const SiftVariantExcSummary *exc, int nexc)
{
	for (int i = 0; i < s->nzones; i++)
		if (!sift_f2_zone_admits(rel, schema, pin, &s->zones[i], g, nrows, exc, nexc, NULL))
			return true;
	return false;
}
